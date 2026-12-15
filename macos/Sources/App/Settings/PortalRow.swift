import DaemonClient
import SwiftUI

struct PortalRow<Details: View>: View {
    let store: PortalStore
    let name: String
    let target: ShareTarget
    var count: Int? = nil
    @ViewBuilder let details: (Binding<String?>) -> Details
    @State private var renameDraft: String?
    @State private var showing = false
    @State private var sharing = false

    var body: some View {
        HStack(spacing: 8) {
            Text(verbatim: name).lineLimit(1).truncationMode(.middle)
            if let count {
                Text(count == 1 ? "1 portal" : "\(count) portals")
                    .foregroundStyle(.secondary).fixedSize()
            }
            Spacer(minLength: 0)
            if store.list?.capabilities.contains(.portalSharing) == true,
                target.kind != .subscription || target.id != "local"
            {
                Button {
                    sharing.toggle()
                } label: {
                    Image(systemName: "square.and.arrow.up")
                        .frame(width: 20, height: 24)
                        .contentShape(Rectangle())
                }
                .foregroundStyle(.secondary, .tertiary)
                .help(target.kind == .portal ? "Share Portal" : "Share Entire Subscription")
                .accessibilityLabel("Share \(name)")
                .disabled(store.busy)
                .popover(isPresented: $sharing, arrowEdge: .trailing) {
                    SharePopover(store: store, target: target, name: name)
                        .presentationBackground(.ultraThickMaterial)
                }
            }
            Button {
                showing.toggle()
            } label: {
                Image(systemName: "slider.horizontal.3")
                    .frame(width: 20, height: 24)
                    .contentShape(Rectangle())
            }
            .foregroundStyle(.secondary, .tertiary)
            .help(count == nil ? "Edit Portal" : "Edit Subscription")
            .accessibilityLabel("Edit \(name)")
            .disabled(store.busy && !showing)
            .popover(isPresented: $showing, arrowEdge: .trailing) {
                details($renameDraft)
                    .presentationBackground(.ultraThickMaterial)
            }
        }
        .buttonStyle(.borderless)
        .symbolRenderingMode(.monochrome)
    }
}

struct PortalTitle: View {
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
                    Button {
                        saveName()
                    } label: {
                        Label("Save Name", systemImage: "checkmark")
                    }
                    .labelStyle(.iconOnly).buttonBorderShape(.circle)
                    .buttonStyle(.glassProminent).controlSize(.small)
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
                    }.contentShape(Rectangle())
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

struct PortalDeleteButton: View {
    let store: PortalStore
    let name: String
    let label: String
    let message: String
    let change: PortalChange
    @Environment(\.dismiss) private var dismiss
    @State private var hovering = false
    @State private var deleting = false

    var body: some View {
        Button {
            deleting = true
        } label: {
            Image(systemName: "trash")
                .foregroundStyle(hovering ? Color.red : Color.secondary)
        }
        .buttonStyle(.plain)
        .disabled(store.busy)
        .onHover { hovering = $0 }
        .help("\(label)…")
        .accessibilityLabel(label)
        .alert("Delete \(name)?", isPresented: $deleting) {
            Button("Delete", role: .destructive) {
                dismiss()
                Task { await store.update(change) }
            }
            Button("Cancel", role: .cancel) {}
        } message: {
            Text(message)
        }
    }
}
