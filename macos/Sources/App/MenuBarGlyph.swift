import AppKit

enum MenuBarGlyph {
    static let connected = image(connected: true)
    static let disconnected = image(connected: false)

    private static func image(connected: Bool) -> NSImage {
        let image = NSImage(size: NSSize(width: 18, height: 18), flipped: false) { @Sendable _ in
            let outer = NSBezierPath(ovalIn: NSRect(x: 6, y: 1.8, width: 8.4, height: 14.4))
            outer.lineWidth = 1.8
            NSColor.black.withAlphaComponent(connected ? 1 : 0.86).setStroke()
            outer.stroke()

            let inner = NSBezierPath(ovalIn: NSRect(x: 7.8, y: 4, width: 4.9, height: 10))
            if connected {
                NSColor.black.withAlphaComponent(0.58).setFill()
                inner.fill()
            } else {
                inner.lineWidth = 1
                NSColor.black.withAlphaComponent(0.52).setStroke()
                inner.stroke()
            }
            return true
        }
        image.isTemplate = true
        image.accessibilityDescription = "Teleport"
        return image
    }
}
