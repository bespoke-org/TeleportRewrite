import DaemonClient
import SwiftUI

extension View {
    func portalIconTarget() -> some View {
        frame(width: 28, height: 28).contentShape(Rectangle())
    }

    func portalGlassIcon(_ glass: Glass = .regular) -> some View {
        frame(width: 22, height: 22)
            .glassEffect(glass.interactive(), in: .circle)
            .portalIconTarget()
    }
}

struct PortalRow: View {
    let store: PortalStore
    let target: PortalTarget
    let defaultName: String
    let shareable: Bool
    var subtitle: String? = nil
    var count: Int? = nil
    @State private var renameDraft: String?
    @State private var showing = false
    @State private var sharing = false

    private var isPortal: Bool { target.kind == .portal }
    private var nameKey: String {
        isPortal ? Destination.nameKey(target.id) : PortalSubscription.nameKey(target.id)
    }

    var body: some View {
        let name = store.names[nameKey] ?? defaultName
        HStack(spacing: 0) {
            Text(verbatim: name).lineLimit(1).truncationMode(.middle)
            if let count {
                Text(count == 1 ? "1 portal" : "\(count) portals")
                    .foregroundStyle(.secondary).fixedSize().padding(.leading, 8)
            }
            Spacer(minLength: 4)
            if shareable, store.list?.capabilities.contains(.portalSharing) == true {
                Button {
                    sharing.toggle()
                } label: {
                    Image(systemName: "square.and.arrow.up").portalIconTarget()
                }
                .foregroundStyle(.secondary, .tertiary)
                .help(isPortal ? "Share Portal" : "Share Entire Subscription")
                .accessibilityLabel(
                    isPortal ? "Share portal \(name)" : "Share entire subscription \(name)"
                )
                .disabled(store.busy)
                .popover(isPresented: $sharing, arrowEdge: .trailing) {
                    SharePopover(store: store, target: target, name: name)
                }
            }
            Button {
                showing.toggle()
            } label: {
                Image(systemName: "slider.horizontal.3").portalIconTarget()
            }
            .foregroundStyle(.secondary, .tertiary)
            .help(isPortal ? "Edit Portal" : "Edit Subscription")
            .accessibilityLabel("Edit \(name)")
            .disabled(store.busy && !showing)
            .popover(isPresented: $showing, arrowEdge: .trailing) {
                PortalEditor(
                    store: store, target: target, nameKey: nameKey, defaultName: defaultName,
                    subtitle: subtitle, draft: $renameDraft)
            }
        }
        .buttonStyle(.borderless)
        .symbolRenderingMode(.monochrome)
    }
}

private struct PortalEditor: View {
    let store: PortalStore
    let target: PortalTarget
    let nameKey: String
    let defaultName: String
    let subtitle: String?
    @Binding var draft: String?
    @Environment(\.dismiss) private var dismiss
    @FocusState private var typing: Bool
    @State private var hoveringTitle = false
    @State private var hoveringDelete = false
    @State private var deleting = false

    private var isPortal: Bool { target.kind == .portal }

    var body: some View {
        let source = isPortal ? nil : store.list?.subscriptions.first { $0.id == target.id }
        let title = source?.defaultName ?? defaultName
        let name = store.names[nameKey] ?? title
        VStack(alignment: .leading, spacing: 14) {
            HStack(alignment: .firstTextBaseline, spacing: 12) {
                header(title, name: name, subtitle: isPortal ? subtitle : source?.host)
                Spacer(minLength: 0)
                if isPortal || target.id != "local",
                    store.list?.capabilities.contains(.portalDeletion) == true
                {
                    deleteButton(name)
                }
            }
            if let source { SubscriptionDetails(store: store, source: source) }
        }
        .portalPopoverLayout()
    }

    private func header(_ title: String, name: String, subtitle: String?) -> some View {
        let renameLabel = isPortal ? "Rename Portal" : "Rename Subscription"
        return VStack(alignment: .leading, spacing: 4) {
            if draft != nil {
                // SwiftUI can still read the field as it disappears after save or cancellation.
                let text = Binding(get: { draft ?? "" }, set: { if draft != nil { draft = $0 } })
                HStack(spacing: 6) {
                    TextField("Name", text: text, prompt: Text(verbatim: title))
                        .labelsHidden()
                        .textFieldStyle(.roundedBorder)
                        .focused($typing)
                        .onSubmit { saveName() }
                        .onExitCommand { draft = nil }
                        .task {
                            // Wait for the popover to lay out the field before requesting focus.
                            await Task.yield()
                            typing = true
                        }
                    Button(action: saveName) {
                        Label("Save Name", systemImage: "checkmark")
                            .labelStyle(.iconOnly).foregroundStyle(.white)
                            .portalGlassIcon(.regular.tint(.accentColor))
                    }
                    .buttonStyle(.plain)
                }
            } else {
                Button {
                    draft = store.names[nameKey] ?? ""
                    hoveringTitle = false
                } label: {
                    HStack(spacing: 6) {
                        Text(verbatim: name).font(.title2.weight(.semibold))
                            .lineLimit(1).truncationMode(.middle)
                        Image(systemName: "pencil")
                            .foregroundStyle(hoveringTitle ? Color.primary : Color.secondary)
                            .accessibilityHidden(true)
                    }.frame(minHeight: 28).contentShape(Rectangle())
                }.buttonStyle(.plain)
                    .onHover { hoveringTitle = $0 }
                    .help(renameLabel).accessibilityHint(renameLabel)
            }
            if let subtitle, !subtitle.isEmpty, isPortal || subtitle != name {
                Text(verbatim: subtitle).font(.callout).foregroundStyle(.secondary)
                    .lineLimit(1).truncationMode(.middle)
            }
        }
    }

    private func saveName() {
        guard let draft else { return }
        store.rename(nameKey, to: draft)
        self.draft = nil
    }

    private func deleteButton(_ name: String) -> some View {
        let label = isPortal ? "Delete Portal" : "Delete Subscription"
        return Button {
            deleting = true
        } label: {
            Image(systemName: "trash")
                .foregroundStyle(hoveringDelete ? Color.red : Color.secondary)
                .portalIconTarget()
        }
        .buttonStyle(.plain)
        .padding(.trailing, -6)
        .disabled(store.busy)
        .onHover { hoveringDelete = $0 }
        .help("\(label)…")
        .accessibilityLabel(label)
        .alert("Delete \(name)?", isPresented: $deleting) {
            Button("Delete", role: .destructive) {
                dismiss()
                let change: PortalChange =
                    isPortal ? .deleteNode(target.id) : .deleteSubscription(target.id)
                Task { await store.update(change) }
            }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text(
                isPortal
                    ? "This removes the standalone portal from Teleport."
                    : "This removes the subscription and its portals from Teleport. Portals available from other sources will remain."
            )
        }
    }
}

struct PortalActionButton: View {
    let title: String
    let icon: String
    var successTitle: String?
    var refreshing = false
    let action: () async -> Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var completed: ContinuousClock.Instant?

    var body: some View {
        let done = completed != nil && !refreshing
        Button {
            Task { completed = await action() ? .now : nil }
        } label: {
            Label {
                Text(done ? successTitle ?? title : title).contentTransition(.opacity)
            } icon: {
                Image(systemName: done ? "checkmark" : icon)
                    .contentTransition(reduceMotion ? .identity : .symbolEffect(.replace))
                    .symbolEffect(
                        .rotate, options: .repeating, isActive: refreshing && !reduceMotion
                    )
                    .frame(width: 14)
            }
        }
        .labelStyle(.titleAndIcon)
        .buttonStyle(.glass).buttonBorderShape(.capsule)
        .accessibilityValue(
            refreshing ? "Refreshing…" : (done && successTitle == nil ? "Refreshed" : "")
        )
        .animation(reduceMotion ? nil : .smooth(duration: 0.22), value: done)
        .task(id: completed) {
            guard completed != nil else { return }
            try? await Task.sleep(for: .seconds(2))
            if !Task.isCancelled { completed = nil }
        }
    }
}
