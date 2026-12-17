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
            // Clicking outside should dismiss the menu without selecting the server beneath it.
            monitor = NSEvent.addLocalMonitorForEvents(
                matching: [.leftMouseDown, .rightMouseDown, .otherMouseDown]
            ) { [weak self] event in
                guard let self, let target = event.window, target !== self.panel else {
                    return event
                }
                let inPicker = PickerActionPanel.isPickerWindow(target, owner: self.window)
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

    static func isPickerWindow(_ target: NSWindow, owner: NSWindow?) -> Bool {
        target === owner || (owner is PickerPanel && target === owner?.parent)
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

final class PickerPanel: NSPanel {
    override var canBecomeKey: Bool { true }

    init(frame: CGRect, host: NSView, parent: NSWindow) {
        super.init(
            contentRect: frame, styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered, defer: false)
        isOpaque = false
        backgroundColor = .clear
        hasShadow = true
        contentView = host
        appearance = parent.effectiveAppearance
        parent.addChildWindow(self, ordered: .above)
    }

    func hide() {
        delegate = nil
        parent?.removeChildWindow(self)
        orderOut(nil)
    }
}
