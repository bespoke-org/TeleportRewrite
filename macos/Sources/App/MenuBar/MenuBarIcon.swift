import AppKit

enum MenuBarIcon {
    nonisolated static let fillRect = NSRect(x: 7.8, y: 4, width: 4.9, height: 10)
    nonisolated static let fillOpacity: CGFloat = 0.5
    static let connected = image(connected: true)
    static let connectedRing = image(connected: true, ringOnly: true)
    static let disconnected = image(connected: false, ringOnly: true)
    static let portals = image(connected: false)
    static let blocked = image(connected: false, blocked: true)

    private static func image(connected: Bool, ringOnly: Bool = false, blocked: Bool = false)
        -> NSImage
    {
        let image = NSImage(size: NSSize(width: 18, height: 18), flipped: false) { @Sendable _ in
            let outer = NSBezierPath(ovalIn: NSRect(x: 6, y: 1.8, width: 8.4, height: 14.4))
            outer.lineWidth = 1.8
            NSColor.black.withAlphaComponent(connected ? 1 : 0.86).setStroke()
            outer.stroke()

            if blocked {
                let slash = NSBezierPath()
                slash.move(to: NSPoint(x: 2, y: 16))
                slash.line(to: NSPoint(x: 16, y: 2))
                slash.lineCapStyle = .round
                slash.lineWidth = 4
                NSGraphicsContext.current?.compositingOperation = .clear
                slash.stroke()
                NSGraphicsContext.current?.compositingOperation = .sourceOver
                slash.lineWidth = 2
                NSColor.black.setStroke()
                slash.stroke()
                return true
            }
            guard !ringOnly else { return true }
            let inner = NSBezierPath(ovalIn: fillRect)
            if connected {
                NSColor.black.withAlphaComponent(fillOpacity).setFill()
                inner.fill()
            } else {
                inner.lineWidth = 1
                NSColor.black.withAlphaComponent(0.52).setStroke()
                inner.stroke()
            }
            return true
        }
        image.isTemplate = true
        image.accessibilityDescription = blocked ? "Teleport kill switch warning" : "Teleport"
        return image
    }
}
