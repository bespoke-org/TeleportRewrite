import SwiftUI

struct PickerActionPanel: NSViewRepresentable {
    let anchor: CGRect
    let content: PickerActionList

    func makeNSView(context: Context) -> Presenter { Presenter() }

    func updateNSView(_ view: Presenter, context: Context) {
        view.anchor = anchor
        view.content = content
        view.present()
    }

    static func dismantleNSView(_ view: Presenter, coordinator: ()) {
        view.hide()
    }

    final class Presenter: NSView, NSWindowDelegate {
        override var isFlipped: Bool { true }
        var anchor = CGRect.zero
        var content: PickerActionList?
        private var panel: MenuPanel?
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
            let panel = MenuPanel(
                contentRect: rect, styleMask: [.borderless, .nonactivatingPanel],
                backing: .buffered, defer: false)
            panel.isOpaque = false
            panel.backgroundColor = .clear
            panel.hasShadow = true
            panel.contentView = host
            panel.appearance = window.effectiveAppearance
            panel.delegate = self
            self.panel = panel
            window.addChildWindow(panel, ordered: .above)
            panel.makeKeyAndOrderFront(nil)
            // Clicking outside should dismiss the menu without selecting the server beneath it.
            monitor = NSEvent.addLocalMonitorForEvents(
                matching: [.leftMouseDown, .rightMouseDown, .otherMouseDown]
            ) { [weak self] event in
                guard let self, event.window !== self.panel else { return event }
                self.content?.dismiss()
                return event.window === self.window ? nil : event
            }
        }

        func windowDidResignKey(_ notification: Notification) {
            content?.dismiss()
        }

        func hide() {
            if let monitor { NSEvent.removeMonitor(monitor) }
            monitor = nil
            if let panel {
                panel.delegate = nil
                panel.parent?.removeChildWindow(panel)
                panel.orderOut(nil)
                self.panel = nil
            }
        }
    }

    private final class MenuPanel: NSPanel {
        override var canBecomeKey: Bool { true }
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
