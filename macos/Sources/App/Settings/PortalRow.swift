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
    private var isLocalFile: Bool { !isPortal && target.id == "local" }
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
                settings
            }
        }
        .buttonStyle(.borderless)
        .symbolRenderingMode(.monochrome)
    }

    private var settings: some View {
        let source = isPortal ? nil : store.list?.subscriptions.first { $0.id == target.id }
        let title = source?.defaultName ?? defaultName
        let name = store.names[nameKey] ?? title
        return VStack(alignment: .leading, spacing: 14) {
            HStack(alignment: .firstTextBaseline, spacing: 12) {
                PortalTitle(
                    store: store, nameKey: nameKey, defaultName: title,
                    subtitle: isPortal ? subtitle : (source?.host == name ? nil : source?.host),
                    renameLabel: isPortal ? "Rename Portal" : "Rename Subscription",
                    draft: $renameDraft)
                Spacer(minLength: 0)
                if !isLocalFile, store.list?.capabilities.contains(.portalDeletion) == true {
                    PortalDeleteButton(store: store, name: name, target: target)
                }
            }
            if let source { SubscriptionDetails(store: store, source: source) }
        }
        .portalPopoverLayout()
    }
}

private struct PortalTitle: View {
    let store: PortalStore
    let nameKey: String
    let defaultName: String
    let subtitle: String?
    let renameLabel: String
    @Binding var draft: String?
    @State private var hoveringTitle = false
    @FocusState private var typing: Bool

    var body: some View {
        let name = store.names[nameKey] ?? defaultName
        VStack(alignment: .leading, spacing: 4) {
            if draft != nil {
                // SwiftUI can still read the field as it disappears after save or cancellation.
                let text = Binding(get: { draft ?? "" }, set: { if draft != nil { draft = $0 } })
                HStack(spacing: 6) {
                    TextField("Name", text: text, prompt: Text(verbatim: defaultName))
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
            if let subtitle, !subtitle.isEmpty {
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
}

private struct PortalDeleteButton: View {
    let store: PortalStore
    let name: String
    let target: PortalTarget
    @Environment(\.dismiss) private var dismiss
    @State private var hovering = false
    @State private var deleting = false

    var body: some View {
        let isPortal = target.kind == .portal
        let label = isPortal ? "Delete Portal" : "Delete Subscription"
        Button {
            deleting = true
        } label: {
            Image(systemName: "trash")
                .foregroundStyle(hovering ? Color.red : Color.secondary)
                .portalIconTarget()
        }
        .buttonStyle(.plain)
        .padding(.trailing, -6)
        .disabled(store.busy)
        .onHover { hovering = $0 }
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
