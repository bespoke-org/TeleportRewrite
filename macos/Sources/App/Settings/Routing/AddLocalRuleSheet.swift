import DaemonClient
import SwiftUI

struct AddLocalRuleSheet: View {
    let routing: RoutingStore
    @State var item = RuleDraft()
    let added: (LocalRule) -> Void
    @Environment(\.dismiss) private var dismiss
    @FocusState private var targetFocused: Bool
    @State private var submitting = false
    @State private var attempted = false
    @State private var failure: String?

    private var rule: LocalRule? { item.rule() }
    private var duplicate: Bool {
        // The refreshed list includes our own rule before the sheet finishes closing.
        guard !submitting, let rule else { return false }
        return routing.snapshot?.matching(rule) != nil
    }

    private var message: String {
        if duplicate { return "Local rule already exists." }
        if !item.target.isEmpty && rule == nil && (attempted || !targetFocused) {
            switch item.kind {
            case .exact, .subdomains: return "Use a name like example.com."
            case .ip: return "Enter an IPv4 or IPv6 address."
            case .cidr: return "Use a network like 192.0.2.0/24."
            case .geosite, .geoip: return "Use a name like \(prompt)."
            }
        }
        return failure ?? ""
    }

    private var prompt: String {
        switch item.kind {
        case .exact, .subdomains: "example.com"
        case .ip: "192.0.2.1 or 2001:db8::1"
        case .cidr: "192.0.2.0/24 or 2001:db8::/32"
        case .geosite: "category-ru"
        case .geoip: "ru"
        }
    }

    var body: some View {
        VStack(spacing: 20) {
            HStack(spacing: 12) {
                Image(systemName: "arrow.triangle.branch")
                    .font(.system(size: 32, weight: .medium))
                    .foregroundStyle(Color.accentColor)
                    .frame(width: 40, height: 40)
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 4) {
                    Text("Add Local Rule").font(.headline)
                    Text(
                        item.route == .direct
                            ? Route.directWarning : "Local rules apply before provider rules."
                    )
                    .font(.subheadline)
                    .lineLimit(1)
                    .minimumScaleFactor(0.9)
                }
                Spacer()
            }
            Grid(alignment: .trailing, horizontalSpacing: 8, verticalSpacing: 8) {
                GridRow {
                    Text("Match:")
                    Picker("Match", selection: $item.kind) {
                        ForEach(LocalKind.allCases, id: \.self) { kind in
                            Text(kind.title).tag(kind)
                        }
                    }
                    .frame(width: 280)
                }
                GridRow {
                    Text("Target:")
                    TextField("Target", text: $item.target, prompt: Text(prompt))
                        .font(.system(size: 12, design: .monospaced))
                        .textFieldStyle(.plain)
                        .autocorrectionDisabled()
                        .focused($targetFocused)
                        .onSubmit(submit)
                        .padding(.horizontal, 12)
                        .frame(width: 280, height: 24)
                        .background(.black.opacity(0.10), in: .rect(cornerRadius: 6))
                        .contentShape(Rectangle())
                        .onTapGesture { targetFocused = true }
                }
                GridRow {
                    Text("Route:")
                    Picker("Route", selection: $item.route) {
                        ForEach(Route.allCases, id: \.self) { route in Text(route.title).tag(route)
                        }
                    }
                    .frame(width: 280)
                }
            }
            .labelsHidden()
            .pickerStyle(.menu)
            .buttonSizing(.flexible)
            HStack(spacing: 12) {
                Text(message).font(.callout).foregroundStyle(.red)
                    .lineLimit(1).minimumScaleFactor(0.9).help(message)
                Spacer(minLength: 0)
                Button("Cancel") { dismiss() }
                    .buttonStyle(.glass)
                    .buttonBorderShape(.capsule)
                    .keyboardShortcut(.cancelAction)
                    .frame(width: 72)
                Button("Add", action: submit)
                    .buttonStyle(.glassProminent)
                    .buttonBorderShape(.capsule)
                    .keyboardShortcut(.defaultAction)
                    .disabled(rule == nil || duplicate)
                    .frame(width: 72)
            }
            .buttonSizing(.flexible)
            .frame(height: 24)
        }
        .padding(20)
        .frame(width: 420, height: 232)
        .presentationBackground { SheetBackground() }
        .disabled(submitting || routing.saving)
        .interactiveDismissDisabled(submitting || routing.saving)
        .onAppear { targetFocused = true }
        .onChange(of: item.kind) {
            attempted = false
            failure = nil
            targetFocused = true
        }
        .onChange(of: item.target) {
            attempted = false
            failure = nil
        }
    }

    private func submit() {
        guard !submitting, !routing.saving else { return }
        guard let rule, !duplicate else {
            attempted = true
            targetFocused = true
            return
        }
        submitting = true
        failure = nil
        Task {
            if await routing.update(.add(rule)) {
                added(routing.snapshot?.matching(rule) ?? rule)
                dismiss()
            } else {
                submitting = false
                failure = routing.notice
                routing.notice = nil
            }
        }
    }
}

private struct SheetBackground: NSViewRepresentable {
    func makeNSView(context: Context) -> NSVisualEffectView {
        let view = NSVisualEffectView()
        view.material = .hudWindow
        // Sample the settings window, not the sheet’s own opaque backing.
        view.blendingMode = .behindWindow
        view.state = .active
        return view
    }

    func updateNSView(_ view: NSVisualEffectView, context: Context) {}
}
