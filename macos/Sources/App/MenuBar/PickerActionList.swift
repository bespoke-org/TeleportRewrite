import SwiftUI

extension View {
    func pickerPopover() -> some View {
        padding(4)
            // The side popover has a wider corner curve than the menu bar window.
            .clipShape(.rect(cornerRadius: 20, style: .continuous).inset(by: 5))
            .font(.system(size: 13))
    }
}

struct PickerAction {
    let title: String
    let icon: String
    let enabled: Bool
    let perform: () -> Void

    init(_ title: String, _ icon: String, enabled: Bool = true, perform: @escaping () -> Void) {
        self.title = title
        self.icon = icon
        self.enabled = enabled
        self.perform = perform
    }
}

struct PickerActionList: View {
    let actions: [PickerAction]
    let height: CGFloat
    let dismiss: () -> Void
    @State private var selected: Int?
    @FocusState private var focused: Bool

    var body: some View {
        VStack(spacing: 0) {
            ForEach(actions.indices, id: \.self) { i in
                let action = actions[i]
                Button {
                    run(action)
                } label: {
                    HStack(spacing: 6) {
                        Image(systemName: action.icon)
                            .symbolRenderingMode(.monochrome)
                            .font(.system(size: 14))
                            .frame(width: 18)
                            .accessibilityHidden(true)
                        Text(action.title)
                        Spacer(minLength: 0)
                    }.padding(.horizontal, 12)
                }
                .buttonStyle(
                    .menuRow(
                        height: height, foreground: action.enabled ? .primary : .secondary,
                        active: selected == i)
                )
                .disabled(!action.enabled)
                .onHover { if $0 { selected = nil } }
            }
        }
        .fixedSize()
        .pickerPopover()
        .glassEffect(.regular, in: .rect(cornerRadius: 16))
        .focusable()
        .focusEffectDisabled()
        .focused($focused)
        .onAppear { focused = true }
        .onChange(of: actions.isEmpty, initial: true) { if actions.isEmpty { dismiss() } }
        .onExitCommand(perform: dismiss)
        .onMoveCommand { direction in
            let enabled = actions.indices.filter { actions[$0].enabled }
            if direction == .down {
                selected = enabled.first { $0 > (selected ?? -1) } ?? enabled.first
            } else if direction == .up {
                selected = enabled.last { $0 < (selected ?? actions.count) } ?? enabled.last
            }
        }
        .onKeyPress(keys: [.return, .space]) { _ in
            guard let selected, actions.indices.contains(selected) else { return .ignored }
            run(actions[selected])
            return .handled
        }
    }

    private func run(_ action: PickerAction) {
        guard action.enabled else { return }
        dismiss()
        action.perform()
    }
}

// Intercept secondary clicks before SwiftUI can activate the underlying server button.
struct SecondaryClick: NSViewRepresentable {
    let frame: CGRect
    let action: (CGRect) -> Void
    @Environment(\.isEnabled) private var isEnabled

    func makeNSView(context: Context) -> ClickView { ClickView() }
    func updateNSView(_ view: ClickView, context: Context) {
        view.originInScrollView = frame.origin
        view.action = isEnabled ? action : nil
    }

    final class ClickView: NSView {
        override var isFlipped: Bool { true }
        var originInScrollView = CGPoint.zero
        var action: ((CGRect) -> Void)?

        override func hitTest(_ point: NSPoint) -> NSView? {
            guard let event = NSApp.currentEvent,
                event.type == .rightMouseDown
                    || (event.type == .leftMouseDown && event.modifierFlags.contains(.control))
            else { return nil }
            return super.hitTest(point)
        }

        override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
        override func rightMouseDown(with event: NSEvent) { mouseDown(with: event) }
        override func mouseDown(with event: NSEvent) {
            let point = convert(event.locationInWindow, from: nil)
            let hit = CGRect(x: point.x, y: point.y, width: 1, height: 1)
            action?(hit.offsetBy(dx: originInScrollView.x, dy: originInScrollView.y))
        }
    }
}
