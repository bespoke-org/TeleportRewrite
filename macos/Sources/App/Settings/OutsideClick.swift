import SwiftUI

// Observe mouse-down without competing with table selection or window dragging.
struct OutsideClick: NSViewRepresentable {
    let clear: () -> Void
    func makeNSView(context: Context) -> Observer { Observer() }
    func updateNSView(_ view: Observer, context: Context) { view.clear = clear }
    final class Observer: NSView {
        var clear: (() -> Void)?
        private var token: Any?
        override func hitTest(_ point: NSPoint) -> NSView? { nil }
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            if let token {
                NSEvent.removeMonitor(token)
                self.token = nil
            }
            guard window != nil else { return }
            token = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown]) {
                [weak self] event in
                if let self, let window = self.window, event.window === window,
                    !self.bounds.contains(self.convert(event.locationInWindow, from: nil))
                {
                    self.clear?()
                }
                return event
            }
        }
    }
}
