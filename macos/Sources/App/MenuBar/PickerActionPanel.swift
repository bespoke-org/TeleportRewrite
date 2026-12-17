import SwiftUI

/// Open beside the click without a popover arrow. Keyboard activation uses the
/// centre of the ellipsis button, so it works even when the pointer is elsewhere.
struct PickerActionPanel: NSViewRepresentable {
    let anchor: CGRect
    let inSubscription: Bool
    let content: PickerActionList

    func makeNSView(context: Context) -> Presenter { Presenter() }

    func updateNSView(_ view: Presenter, context: Context) {
        view.inSubscription = inSubscription
        view.anchor = anchor
        view.content = content
        view.present()
    }

    static func dismantleNSView(_ view: Presenter, coordinator: ()) {
        view.hide()
    }

    final class Presenter: NSView, NSWindowDelegate {
        override var isFlipped: Bool { true }
        var inSubscription = false
        var anchor = CGRect.zero
        var content: PickerActionList?
        private var panel: PickerPanel?
        private var monitor: Any?

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            if window == nil { hide() } else { present() }
        }

        func present() {
            guard let window, let content else { return }
            if let host = panel?.contentView as? NSHostingView<PickerActionList> {
                host.rootView = content
                return
            }
            let host = NSHostingView(rootView: content)
            var origin = CGPoint(x: anchor.midX, y: anchor.midY)
            if let event = NSApp.currentEvent, event.window === window, event.type == .leftMouseUp {
                let click = convert(event.locationInWindow, from: nil)
                if anchor.contains(click) { origin = click }
            }
            let point = window.convertPoint(toScreen: convert(origin, to: nil))
            guard
                let screen = NSScreen.screens.first(where: { $0.frame.contains(point) })
                    ?? window.screen
            else { return }
            let rect = PickerActionPanel.placement(
                at: point, size: host.fittingSize, in: screen.visibleFrame)
            let panel = PickerPanel(frame: rect, host: host, parent: window)
            panel.delegate = self
            self.panel = panel
            panel.makeKeyAndOrderFront(nil)
            // A dismissal click in either picker window could switch an active VPN.
            // Consume it there and let unrelated windows handle their own clicks.
            monitor = NSEvent.addLocalMonitorForEvents(
                matching: [.leftMouseDown, .rightMouseDown, .otherMouseDown]
            ) { [weak self] event in
                guard let self, let target = event.window, target !== self.panel else {
                    return event
                }
                let inPicker = PickerActionPanel.isPickerWindow(
                    target, owner: self.window, inSubscription: self.inSubscription)
                self.content?.dismiss()
                return inPicker ? nil : event
            }
        }

        func windowDidResignKey(_ notification: Notification) {
            content?.dismiss()
        }

        func hide() {
            if let monitor { NSEvent.removeMonitor(monitor) }
            monitor = nil
            panel?.hide()
            panel = nil
        }
    }

    static func isPickerWindow(_ target: NSWindow, owner: NSWindow?, inSubscription: Bool) -> Bool {
        target === owner || (inSubscription && target === owner?.parent)
    }

    static func placement(at point: CGPoint, size: CGSize, in screen: CGRect) -> CGRect {
        let bounds = screen.insetBy(dx: 4, dy: 4)
        var x = point.x + 4
        var y = point.y - size.height - 4
        if x + size.width > bounds.maxX { x = point.x - size.width - 4 }
        if y < bounds.minY { y = point.y + 4 }
        return CGRect(
            x: max(bounds.minX, min(x, bounds.maxX - size.width)),
            y: max(bounds.minY, min(y, bounds.maxY - size.height)),
            width: size.width, height: size.height)
    }
}
