import DaemonClient
import Network
import SwiftUI

struct DestinationPicker: View {
    let model: ConnectionModel
    let rowHeight: CGFloat
    @State private var browsing = false

    private var selectedID: String? {
        model.catalog.list?.selectedID(for: model.status)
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
        let wanted = Set(favouriteIDs)
        var byID: [String: Destination] = [:]
        var standalone: [Destination] = []
        var groups: [String: [Destination]] = [:]
        for var node in list.nodes {
            if let id = node.source?.id {
                groups[id, default: []].append(node)
            } else {
                node.name = node.displayName(names)
                standalone.append(node)
            }
            if wanted.contains(node.id) { byID[node.id] = node }
        }
        self.standalone = standalone
        favourites = favouriteIDs.compactMap { byID.removeValue(forKey: $0) }

        var defaults = [String: String]()
        for source in list.subscriptions { defaults[source.id] = source.defaultName }
        subscriptions = groups.map { id, nodes in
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
    var copyableAddress: String? {
        // Imported endpoints can contain arbitrary text. Only copy a complete host and port.
        guard `protocol` != "balancer", let endpoint,
            let parts = URLComponents(string: "//" + endpoint),
            let host = parts.host, let asciiHost = parts.encodedHost,
            let port = parts.port, (1...65535).contains(port),
            endpoint == "\(host):\(port)" || endpoint == "\(asciiHost):\(port)",
            Self.isServerHost(asciiHost)
        else { return nil }
        return endpoint
    }

    private static func isServerHost(_ host: String) -> Bool {
        if host.hasPrefix("[") && host.hasSuffix("]") {
            return !host.contains("%") && IPv6Address(String(host.dropFirst().dropLast())) != nil
        }
        if host.wholeMatch(of: /[0-9.]+/) != nil {
            return host.split(separator: ".").count == 4 && IPv4Address(host) != nil
        }
        let name = host.hasSuffix(".") ? host.dropLast() : host[...]
        return name.utf8.count <= 253
            && name.split(separator: ".", omittingEmptySubsequences: false).allSatisfy {
                $0.wholeMatch(of: /[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?/) != nil
            }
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
    var parentActions: Binding<Bool>?
    let dismiss: () -> Void
    let choose: (String) -> Void

    private enum Panel: Hashable {
        case subscription(String)
        case serverActions(String, favourite: Bool)
        case subscriptionActions(String)
        case favouriteActions
    }

    @FocusState private var focused: Bool
    @Environment(\.isEnabled) private var isEnabled
    @State private var panel: Panel?
    @State private var pointerInside = false
    @State private var childShowingActions = false
    @State private var favouritesFrame = CGRect.zero
    @State private var anchor = CGRect.zero
    @State private var copiedID: String?
    private let rowHeight: CGFloat = 24

    // With the popover inset, 14 points cuts through the next label to hint at scrolling.
    private var maxHeight: CGFloat { 11 * rowHeight + 14 }

    private var canProbe: Bool { list.capabilities.contains(.probe) }

    private var showingSubscription: Binding<Bool> {
        Binding(
            get: { panel != nil && !showingActions },
            set: { if !$0 && !showingActions { panel = nil } }
        )
    }

    private func show(_ next: Panel, at frame: CGRect) {
        guard isEnabled else { return }
        anchor = frame
        panel = showingActions && next == panel ? nil : next
    }

    private var showingActions: Bool {
        if case .subscription = panel { return false }
        return panel != nil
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
                            favouritesHeading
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
                .frame(height: min(maxHeight, CGFloat(count) * rowHeight))
                .onChange(of: favourites.count) {
                    if case .subscription(let id) = panel { reader.scrollTo(id) }
                }
                .onScrollPhaseChange { _, phase in
                    if phase.isScrolling { panel = nil }
                }
                .background {
                    if showingActions, let panel {
                        let list = PickerActionList(actions: actions(for: panel), height: rowHeight)
                        {
                            self.panel = nil
                        }
                        PickerActionPanel(
                            anchor: anchor, inSubscription: parentActions != nil, content: list
                        ).id(panel)
                            .onAppear { parentActions?.wrappedValue = true }
                            .onDisappear { parentActions?.wrappedValue = false }
                    }
                }
                // TODO: Keep the list still when favourites move the subscription row.
                // For now the native popover follows its anchor so the arrow stays on the right row.
                .popover(
                    isPresented: showingSubscription, attachmentAnchor: .rect(.rect(anchor)),
                    arrowEdge: .trailing
                ) {
                    if case .subscription(let id) = panel,
                        let source = subscriptions.first(where: { $0.id == id })
                    {
                        DestinationMenu(
                            model: model, list: list, title: source.name, nodes: source.nodes,
                            selectedID: selectedID, parentActions: $childShowingActions,
                            dismiss: { panel = nil }, choose: selectFromSubscription
                        )
                        .id(id)
                        // Let the parent’s ellipsis replace its hover-opened list.
                        .interactiveDismissDisabled(pointerInside || childShowingActions)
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
                        // Keep five whole rows above the selection so the partial row stays below.
                        let y = 5 * rowHeight / (maxHeight - rowHeight)
                        reader.scrollTo(id, anchor: UnitPoint(x: 0.5, y: y))
                    }
                }
            }
        }
        .frame(width: 280)
        .pickerPopover()
        .onHover { pointerInside = $0 }
        .onChange(of: isEnabled) { if !isEnabled { panel = nil } }
        .onChange(of: panel) { childShowingActions = false }
        .onDisappear { panel = nil }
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
            panel = nil
        } completion: {
            choose(id)
        }
    }

    @ViewBuilder private var favouritesHeading: some View {
        if canProbe {
            let openActions = { show(.favouriteActions, at: favouritesFrame) }
            Button(action: openActions) {
                heading("Favourites").contentShape(.rect)
            }
            .buttonStyle(.plain)
            .focusable()
            .onKeyPress(keys: [.return, .space]) { _ in
                openActions()
                return .handled
            }
            .accessibilityLabel("Actions for Favourites")
            .onGeometryChange(for: CGRect.self, of: { $0.frame(in: .scrollView) }) {
                favouritesFrame = $0
            }
            .overlay {
                SecondaryClick(frame: favouritesFrame) { show(.favouriteActions, at: $0) }
            }
        } else {
            heading("Favourites")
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
            let target = Panel.serverActions(node.id, favourite: favouriteSection)
            PickerRow(
                name: label, selected: node.id == selectedID, busy: checking,
                detail: list.probes[node.id]?.label, copied: copiedID == node.id,
                height: rowHeight, active: panel == target
            ) { _ in
                choose(node.id)
            } showActions: {
                show(target, at: $0)
            }
            .onHover { if $0 && !showingActions && !childShowingActions { panel = nil } }
            .id(favouriteSection ? "favourite." + node.id : node.id)
        }
    }

    private func subscriptionRow(_ source: DestinationGroups.Subscription) -> some View {
        let checking = source.nodes.contains { model.destinations.checking[$0.id] != nil }
        let selected = source.nodes.contains { $0.id == selectedID }
        return PickerRow(
            name: source.name, selected: selected,
            busy: checking || model.portals.refreshingID == source.id,
            detail: String(source.nodes.count), height: rowHeight,
            subscription: true, expandOnHover: !showingActions && !childShowingActions,
            active: panel == .subscription(source.id) || panel == .subscriptionActions(source.id),
            hasActions: canProbe || canRefresh(source.id),
            subscriptionAnchor: panel == .subscription(source.id) ? $anchor : nil,
            open: { show(.subscription(source.id), at: $0) },
            showActions: { show(.subscriptionActions(source.id), at: $0) }
        )
    }

    private func canRefresh(_ id: String) -> Bool {
        id != "local" && list.capabilities.contains(.subscriptionFetch)
    }

    private func actions(for target: Panel) -> [PickerAction] {
        switch target {
        case .serverActions(let id, let favourite):
            guard let node = (favourite ? favourites : nodes).first(where: { $0.id == id }) else {
                return []
            }
            let saved = model.portals.favouriteIDs.contains(id)
            var result = [
                PickerAction(
                    saved ? "Remove from Favourites" : "Add to Favourites",
                    saved ? "bookmark.slash" : "bookmark"
                ) { model.portals.toggleFavourite(id) }
            ]
            if canProbe {
                result.append(
                    PickerAction(
                        "Check Latency", "speedometer",
                        enabled: model.destinations.checking[id] == nil
                    ) {
                        model.destinations.checkLatency([node])
                    })
            }
            if let address = node.copyableAddress {
                result.append(
                    PickerAction("Copy Address", "doc.on.doc") {
                        NSPasteboard.general.clearContents()
                        if NSPasteboard.general.setString(address, forType: .string) {
                            copiedID = id
                        } else {
                            model.destinations.notice = "Couldn’t copy the address."
                        }
                    })
            }
            return result
        case .favouriteActions:
            return checkAll(favourites)
        case .subscriptionActions(let id):
            guard let source = subscriptions.first(where: { $0.id == id }) else { return [] }
            var result = checkAll(source.nodes)
            if canRefresh(id) {
                result.append(
                    PickerAction(
                        "Refresh Subscription", "arrow.triangle.2.circlepath",
                        enabled: !model.portals.busy
                    ) {
                        Task { await model.refreshSubscription(id) }
                    })
            }
            return result
        case .subscription: return []
        }
    }

    private func checkAll(_ servers: [Destination]) -> [PickerAction] {
        guard canProbe else { return [] }
        let enabled = servers.contains { model.destinations.checking[$0.id] == nil }
        return [
            PickerAction("Check All Latencies", "speedometer", enabled: enabled) {
                model.destinations.checkLatency(servers)
            }
        ]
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
                // Hover can reveal the actions button after the animation starts.
                // Restart with the new distance and reset on exit.
                .id(scrolling ? overflow : 0)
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

struct PickerRowDetail: View {
    let busy: Bool
    let label: String?
    let hovered: Bool
    @Binding var width: CGFloat

    var body: some View {
        HStack(spacing: 0) {
            if busy {
                ProgressView().controlSize(.mini)
            } else if let label {
                Text(verbatim: label)
                    .font(.system(size: 11)).monospacedDigit().fixedSize()
            }
        }
        // Shrinking the action target under the pointer could turn a click into a VPN switch.
        .frame(minWidth: hovered ? width : 0, alignment: .trailing)
        .onGeometryChange(for: CGFloat.self, of: \.size.width) { width = $0 }
    }
}

struct PickerRow: View {
    let name: String
    let selected: Bool
    let busy: Bool
    let detail: String?
    var copied = false
    let height: CGFloat
    var subscription = false
    var expandOnHover = false
    var active = false
    var hasActions = true
    var subscriptionAnchor: Binding<CGRect>?
    let open: (CGRect) -> Void
    let showActions: (CGRect) -> Void
    @State private var frame = CGRect.zero
    @State private var buttonFrame = CGRect.zero
    @State private var detailWidth: CGFloat = 0
    @State private var hovered = false
    @Environment(\.colorSchemeContrast) private var contrast
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private let actionWidth: CGFloat = 24
    private let horizontalInset: CGFloat = 12

    private var detailOpacity: Double { contrast == .increased ? 1 : 0.5 }

    private var showsDots: Bool {
        hasActions && hovered
    }

    var body: some View {
        ZStack(alignment: .trailing) {
            Button {
                open(frame)
            } label: {
                HStack(spacing: detailWidth > 0 && !showsDots ? 6 : 0) {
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
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.trailing, showsDots ? actionWidth : 0)
                    PickerRowDetail(
                        busy: busy, label: copied ? "Copied" : detail, hovered: showsDots,
                        width: $detailWidth
                    )
                    .opacity(busy ? 1 : detailOpacity)
                }
                .padding(.horizontal, horizontalInset).frame(height: height).contentShape(.rect)
            }
            .buttonStyle(.plain)
            .accessibilityAddTraits(selected ? .isSelected : [])

            if hasActions {
                // A quick click on the trailing control must never select the server.
                Button {
                    showActions(buttonFrame)
                } label: {
                    Image(systemName: "ellipsis").font(.system(size: 12, weight: .bold))
                        .opacity(showsDots ? 1 : 0)
                        .transaction(value: showsDots) { transaction in
                            // Clear the dots before the title reclaims their space.
                            transaction.animation =
                                showsDots && !reduceMotion ? .easeInOut(duration: 0.16) : nil
                        }
                        .opacity(detailOpacity)
                        .frame(
                            width: actionWidth, height: height,
                            alignment: detailWidth == 0 ? .trailing : .center
                        )
                        .padding(.trailing, detailWidth + horizontalInset)
                        .contentShape(.rect)
                }
                .buttonStyle(.plain)
                .onGeometryChange(for: CGRect.self, of: { $0.frame(in: .scrollView) }) {
                    buttonFrame = $0
                }
                .accessibilityLabel("Actions for \(name)")
            }
        }
        .modifier(MenuRowHighlight(isPressed: active, foreground: .primary))
        .overlay {
            if hasActions { SecondaryClick(frame: frame, action: showActions) }
        }
        .onGeometryChange(for: CGRect.self) { proxy in
            proxy.frame(in: .scrollView)
        } action: {
            frame = $0
            subscriptionAnchor?.wrappedValue = $0
        }
        .onHover {
            hovered = $0
            if expandOnHover && $0 { open(frame) }
        }
    }
}
