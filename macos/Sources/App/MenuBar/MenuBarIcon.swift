import AppKit

enum MenuBarIcon {
    nonisolated static let fillRect = NSRect(x: 7.8, y: 4, width: 4.9, height: 10)
    static let portals = image(outerOpacity: 0.86, inner: .outline)
    static let disconnected = image(outerOpacity: 0.86)
    static let connectedRing = image(outerOpacity: 1)
    static let connected = image(outerOpacity: 1, inner: .fill)

    private enum Inner { case outline, fill }

    private static func image(outerOpacity: CGFloat, inner: Inner? = nil) -> NSImage {
        let image = NSImage(size: NSSize(width: 18, height: 18), flipped: false) { @Sendable _ in
            let outer = NSBezierPath(ovalIn: NSRect(x: 6, y: 1.8, width: 8.4, height: 14.4))
            outer.lineWidth = 1.8
            NSColor.black.withAlphaComponent(outerOpacity).setStroke()
            outer.stroke()

            guard let inner else { return true }
            let oval = NSBezierPath(ovalIn: fillRect)
            switch inner {
            case .fill:
                NSColor.black.withAlphaComponent(0.58).setFill()
                oval.fill()
            case .outline:
                oval.lineWidth = 1
                NSColor.black.withAlphaComponent(0.52).setStroke()
                oval.stroke()
            }
            return true
        }
        image.isTemplate = true
        image.accessibilityDescription = "Teleport"
        return image
    }
}
