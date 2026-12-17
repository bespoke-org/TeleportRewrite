import DaemonClient
import SwiftUI

struct DestinationPicker: View {
    let model: ConnectionModel
    let rowHeight: CGFloat
    @State private var browsing = false

    private var selectedID: String? {
        model.catalog.list?.selectedID(for: model.status, pendingChange: model.pendingChange)
    }

    private var reloading: Bool {
        if case .loading(.some) = model.catalog { return true }
        return false
    }

    private var isEnabled: Bool {
        // Keep the open picker in place while the refreshed subscription replaces its rows.
        guard model.pendingChange == nil, let list = model.catalog.list, !list.nodes.isEmpty
        else { return false }
        if case .failed = model.catalog { return false }
        if reloading && !browsing { return false }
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
                let groups = DestinationGroups(
                    list, names: model.portals.names, favouriteIDs: model.portals.favouriteIDs)
                DestinationMenu(
                    model: model, list: list, favourites: groups.favourites,
                    nodes: groups.standalone,
                    subscriptions: groups.subscriptions,
                    selectedID: selectedID, dismiss: { browsing = false }
                ) { id in
                    browsing = false
                    model.chooseDestination(id)
                }
                .disabled(reloading)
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

    let favourites: [Destination]
    let standalone: [Destination]
    let subscriptions: [Subscription]

    init(_ list: DestinationList, names: [String: String] = [:], favouriteIDs: [String] = []) {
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
        let wanted = Set(favouriteIDs)
        var byID: [String: Destination] = [:]
        for node in standalone where wanted.contains(node.id) { byID[node.id] = node }
        for source in subscriptions {
            for node in source.nodes where wanted.contains(node.id) { byID[node.id] = node }
        }
        favourites = favouriteIDs.compactMap { byID.removeValue(forKey: $0) }
    }
}

extension Destination {
    var copyableAddress: String? {
        guard `protocol` != "balancer", let endpoint, !endpoint.isEmpty else { return nil }
        return endpoint
    }

    var detailedName: String {
        [`protocol`, name, endpoint ?? id].compactMap { $0 }.joined(separator: " · ")
    }
}

private struct DestinationMenu: View {
    let model: ConnectionModel
    let list: DestinationList
    var favourites: [Destination] = []
    var title: String?
    let nodes: [Destination]
    var subscriptions: [DestinationGroups.Subscription] = []
    let selectedID: String?
    let dismiss: () -> Void
    let choose: (String) -> Void

    @FocusState private var focused: Bool
    @State private var expanded: String?
    @State private var anchor = CGRect.zero
    @State private var copiedID: String?
    private let rowHeight: CGFloat = 24

    private var canProbe: Bool { list.capabilities.contains(.probe) }

    private var showingSubscription: Binding<Bool> {
        Binding(get: { expanded != nil }, set: { if !$0 { expanded = nil } })
    }

    var body: some View {
        let mixed = !nodes.isEmpty && (!subscriptions.isEmpty || !favourites.isEmpty)
        let count =
            nodes.count + subscriptions.count + (mixed ? 1 : 0) + (subscriptions.isEmpty ? 0 : 1)
            + (favourites.isEmpty ? 0 : favourites.count + 1)
        VStack(spacing: 0) {
            if let title { heading(title) }
            ScrollViewReader { reader in
                ScrollView {
                    LazyVStack(spacing: 0) {
                        if !favourites.isEmpty {
                            heading("Favourites")
                                .contentShape(.rect)
                                .contextMenu { checkAll(favourites).labelStyle(.titleAndIcon) }
                            serverRows(favourites, favouriteSection: true)
                        }
                        if mixed { heading("Standalone") }
                        serverRows(nodes)
                        if !subscriptions.isEmpty { heading("Subscriptions") }
                        ForEach(subscriptions) { source in
                            subscriptionRow(source)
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
                    if let source = subscriptions.first(where: { $0.id == expanded }) {
                        DestinationMenu(
                            model: model, list: list, title: source.name, nodes: source.nodes,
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
                    guard favourites.isEmpty else { return }
                    if let id = subscriptions.first(where: {
                        $0.nodes.contains { $0.id == selectedID }
                    })?.id ?? selectedID {
                        reader.scrollTo(id, anchor: .center)
                    }
                }
            }
        }
        .padding(4)
        .frame(width: 288)
        // The side popover has a wider corner curve than the menu bar window.
        .clipShape(.rect(cornerRadius: 20, style: .continuous).inset(by: 5))
        .font(.system(size: 13))
        .onExitCommand(perform: dismiss)
        .task(id: copiedID) {
            guard copiedID != nil else { return }
            do { try await Task.sleep(for: .seconds(1)) } catch { return }
            copiedID = nil
        }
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

    @ViewBuilder private func serverRows(_ servers: [Destination], favouriteSection: Bool = false)
        -> some View
    {
        let names = Dictionary(grouping: servers, by: \.name)
        ForEach(servers) { node in
            let duplicate = (names[node.name]?.count ?? 0) > 1
            let label = duplicate ? node.detailedName : node.name
            let checking = model.destinations.checking[node.id] != nil
            PickerRow(
                name: label, selected: node.id == selectedID, busy: checking,
                detail: copiedID == node.id ? "Copied" : list.probes[node.id]?.label,
                height: rowHeight
            ) { _ in
                choose(node.id)
            } commands: {
                let saved = model.portals.favouriteIDs.contains(node.id)
                Button(
                    saved ? "Remove from Favourites" : "Add to Favourites",
                    systemImage: saved ? "bookmark.slash" : "bookmark"
                ) {
                    model.portals.toggleFavourite(node.id)
                }
                if canProbe {
                    Button("Check Latency", systemImage: "arrow.clockwise") {
                        model.destinations.checkLatency([node])
                    }.disabled(checking)
                }
                if let address = node.copyableAddress {
                    Button("Copy Address", systemImage: "doc.on.doc") {
                        NSPasteboard.general.clearContents()
                        if NSPasteboard.general.setString(address, forType: .string) {
                            copiedID = node.id
                        } else {
                            model.destinations.notice = "Couldn’t copy the address."
                        }
                    }
                }
            }
            .onHover { if $0 { expanded = nil } }
            .id(favouriteSection ? "favourite." + node.id : node.id)
        }
    }

    @ViewBuilder private func checkAll(_ servers: [Destination]) -> some View {
        if canProbe {
            Button("Check All Latencies", systemImage: "arrow.clockwise") {
                model.destinations.checkLatency(servers)
            }
            .disabled(servers.allSatisfy { model.destinations.checking[$0.id] != nil })
        }
    }

    private func subscriptionRow(_ source: DestinationGroups.Subscription) -> some View {
        let refreshable = source.id != "local" && list.capabilities.contains(.subscriptionFetch)
        let checking = source.nodes.contains { model.destinations.checking[$0.id] != nil }
        return PickerRow(
            name: source.name, selected: source.nodes.contains { $0.id == selectedID },
            busy: checking || model.portals.refreshingID == source.id,
            detail: String(source.nodes.count), height: rowHeight,
            subscription: true, active: expanded == source.id, hasActions: canProbe || refreshable
        ) { rect in
            anchor = rect
            expanded = source.id
        } commands: {
            checkAll(source.nodes)
            if refreshable {
                Button("Refresh Subscription", systemImage: "arrow.triangle.2.circlepath") {
                    Task { await model.refreshSubscription(source.id) }
                }.disabled(model.portals.busy)
            }
        }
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
        let scrolling = hovered && !reduceMotion && overflow > 0
        ViewThatFits(in: .horizontal) {
            label
            label.fixedSize()
                .onGeometryChange(for: CGFloat.self, of: \.size.width) { textWidth = $0 }
                .frame(minWidth: 0, maxWidth: .infinity, alignment: .leading)
                .onGeometryChange(for: CGFloat.self, of: \.size.width) { visibleWidth = $0 }
                .keyframeAnimator(initialValue: CGFloat.zero, repeating: scrolling) {
                    view, offset in
                    view.offset(x: -offset)
                        .mask(Self.fade(left: offset, right: overflow - offset))
                } keyframes: { _ in
                    let duration = overflow / 62
                    LinearKeyframe(0, duration: 0.45)
                    LinearKeyframe(overflow, duration: duration)
                    LinearKeyframe(overflow, duration: 1)
                    LinearKeyframe(0, duration: duration)
                }
                // Reset immediately when the pointer leaves, even mid-cycle.
                .id(scrolling)
                .help(reduceMotion ? text : "")
        }
        .lineLimit(1)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(label)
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

private struct PickerRow<Commands: View>: View {
    let name: String
    let selected: Bool
    let busy: Bool
    let detail: String?
    let height: CGFloat
    var subscription = false
    var active = false
    var hasActions = true
    let open: (CGRect) -> Void
    @ViewBuilder let commands: () -> Commands
    @State private var frame = CGRect.zero
    @State private var hovered = false
    private let detailWidth: CGFloat = 46

    var body: some View {
        ZStack(alignment: .trailing) {
            Button {
                open(frame)
            } label: {
                HStack(spacing: 6) {
                    if subscription {
                        Image(systemName: "chevron.left").font(.caption.weight(.semibold))
                            .frame(width: 12).foregroundStyle(.secondary)
                    }
                    NodeName(text: name)
                    if selected {
                        Image(systemName: "checkmark").font(.caption.weight(.semibold))
                            .fixedSize().accessibilityHidden(true)
                    }
                    Spacer(minLength: hasActions ? 28 : 0)
                    Group {
                        if busy {
                            ProgressView().controlSize(.mini)
                        } else if let detail {
                            MenuDetail(text: detail).fixedSize()
                        } else {
                            Color.clear
                        }
                    }.frame(width: detailWidth, alignment: .trailing)
                }
                .padding(.horizontal, 12).frame(height: height).contentShape(.rect)
            }
            .buttonStyle(.plain)
            .accessibilityAddTraits(selected ? .isSelected : [])

            if hasActions {
                // Only hide the glyph. Hiding the menu itself lets a fast click select the server.
                Menu {
                    commands().labelStyle(.titleAndIcon)
                } label: {
                    Group {
                        if hovered {
                            Image(systemName: "ellipsis").font(.system(size: 12, weight: .bold))
                        } else {
                            Color.clear
                        }
                    }.frame(width: 24, height: 22).contentShape(.rect)
                }
                .menuIndicator(.hidden).menuStyle(.borderlessButton).fixedSize()
                .frame(width: 25, height: height)
                .accessibilityLabel("Actions for \(name)")
                .padding(.trailing, 12 + detailWidth + 4)
            }
        }
        .modifier(MenuRowHighlight(isPressed: active, foreground: .primary))
        .contextMenu { commands().labelStyle(.titleAndIcon) }
        .onGeometryChange(for: CGRect.self) { [subscription] proxy in
            subscription ? proxy.frame(in: .scrollView) : .zero
        } action: {
            frame = $0
        }
        .onHover {
            hovered = $0
            if subscription && $0 { open(frame) }
        }
    }
}
