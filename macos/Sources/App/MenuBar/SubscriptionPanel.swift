import SwiftUI

/// Editing favourites moves the subscription row. A native popover follows it,
/// moving servers under the pointer. Keep the window still and redraw only the tail.
struct SubscriptionPanel<Content: View>: NSViewRepresentable {
    let anchor: CGRect
    let dismiss: () -> Void
    @ViewBuilder let content: Content

    func makeNSView(context: Context) -> Presenter { Presenter() }

    func updateNSView(_ view: Presenter, context: Context) {
        view.subscription = self
        view.present()
    }

    static func dismantleNSView(_ view: Presenter, coordinator: ()) { view.hide() }

    final class Presenter: NSView, NSWindowDelegate {
        override var isFlipped: Bool { true }
        var subscription: SubscriptionPanel?
        private var panel: PickerPanel?
        private var placement: SubscriptionPlacement?
        private var monitor: Any?

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            if window == nil { hide() } else { present() }
        }

        func present() {
            guard let window, let subscription, let screen = window.screen else { return }
            if panel != nil {
                updateArrow()
                return
            }
            let row = window.convertToScreen(convert(subscription.anchor, to: nil))
            let host = NSHostingView(rootView: Bubble(content: subscription.content))
            let placement = SubscriptionPlacement(
                row: row, size: host.fittingSize, screen: screen.visibleFrame)
            let panel = PickerPanel(frame: placement.frame, host: host, parent: window)
            panel.delegate = self
            self.placement = placement
            self.panel = panel
            updateArrow()
            // The parent popover recenters after SwiftUI has measured the new row position.
            NotificationCenter.default.addObserver(
                self, selector: #selector(parentResized(_:)), name: NSWindow.didResizeNotification,
                object: window)
            panel.makeKeyAndOrderFront(nil)
            monitor = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseUp, .rightMouseUp]) {
                [weak self] event in
                guard let self, self.panel?.isVisible == true, let target = event.window,
                    target !== self.window,
                    target !== self.panel, target.parent !== self.panel
                else { return event }
                // Let the menu bar finish handling the click before closing its popover.
                let dismiss = self.subscription?.dismiss
                DispatchQueue.main.async { dismiss?() }
                return event
            }
        }

        @objc private func parentResized(_ notification: Notification) { updateArrow() }

        func windowDidMove(_ notification: Notification) {
            // AppKit can drag child windows along when a popover hits the screen edge.
            guard let panel, let placement, panel.frame.origin != placement.frame.origin else {
                return
            }
            panel.setFrameOrigin(placement.frame.origin)
            updateArrow()
        }

        private func updateArrow() {
            guard let window, let subscription, let panel, let placement,
                let host = panel.contentView as? NSHostingView<Bubble>
            else { return }
            let row = window.convertToScreen(convert(subscription.anchor, to: nil))
            host.rootView = Bubble(content: subscription.content, shape: placement.shape(for: row))
        }

        func hide() {
            if let monitor { NSEvent.removeMonitor(monitor) }
            monitor = nil
            NotificationCenter.default.removeObserver(self)
            panel?.hide()
            panel = nil
        }
    }

    private struct Bubble: View {
        let content: Content
        var shape = SubscriptionShape(tip: 0, onLeft: true)

        var body: some View {
            content
                .padding(shape.onLeft ? .trailing : .leading, SubscriptionShape.depth)
                .glassEffect(.regular, in: shape)
                .overlay {
                    shape.stroke(.primary.opacity(0.13), lineWidth: 0.6).allowsHitTesting(false)
                }
        }
    }
}

struct SubscriptionPlacement {
    let frame: CGRect

    init(row: CGRect, size: CGSize, screen: CGRect) {
        let bounds = screen.insetBy(dx: 4, dy: 4)
        let left = row.minX - size.width - 3
        let x = left >= bounds.minX ? left : row.maxX + 3
        let y = min(max(row.midY - size.height / 2, bounds.minY), bounds.maxY - size.height)
        frame = CGRect(
            x: min(x, bounds.maxX - size.width), y: y, width: size.width, height: size.height)
    }

    func shape(for row: CGRect) -> SubscriptionShape {
        SubscriptionShape(tip: frame.maxY - row.midY, onLeft: frame.midX < row.midX)
    }
}

nonisolated struct SubscriptionShape: Shape {
    static let depth: CGFloat = 10
    let tip: CGFloat
    let onLeft: Bool

    func path(in rect: CGRect) -> Path {
        let body = CGRect(
            x: rect.minX + (onLeft ? 0 : Self.depth), y: rect.minY, width: rect.width - Self.depth,
            height: rect.height)
        let outline = Path(
            roundedRect: body, cornerRadius: PickerPanel.popoverRadius, style: .continuous)
        // Never point at a neighbouring subscription if the anchor moves past a short list.
        guard (0...rect.height).contains(tip) else { return outline }
        let x = onLeft ? body.maxX : body.minX
        let y = min(max(tip, 24), rect.height - 24)
        func point(_ dx: CGFloat, _ dy: CGFloat) -> CGPoint {
            CGPoint(x: x + (onLeft ? dx : -dx), y: rect.minY + y + dy)
        }
        let offset = tip - y
        var tail = Path()
        tail.move(to: point(-4, -16))
        tail.addLine(to: point(0, -16))
        tail.addCurve(
            to: point(Self.depth, offset), control1: point(0, -9),
            control2: point(Self.depth, offset - 5))
        tail.addCurve(
            to: point(0, 16), control1: point(Self.depth, offset + 5), control2: point(0, 9))
        tail.addLine(to: point(-4, 16))
        tail.closeSubpath()
        return outline.union(tail)
    }
}
