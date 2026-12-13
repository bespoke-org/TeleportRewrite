import SwiftUI

struct MenuBarLabel: View {
    let connected: Bool
    @AppStorage("animateMenuBarIcon") private var animate = true
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var hasOverlay = false

    var body: some View {
        let motion = animate && !reduceMotion
        // MenuBarExtra flattens the label to a template. Keep a complete static
        // icon if SwiftUI ever stops exposing the native button.
        let openIcon = motion && hasOverlay ? MenuBarIcon.connectedRing : MenuBarIcon.connected
        Image(nsImage: connected ? openIcon : MenuBarIcon.disconnected)
            .accessibilityLabel("Teleport")
            .accessibilityIdentifier("teleportStatusItem")
            .task(id: [connected, motion]) {
                guard !Task.isCancelled else { return }
                for window in NSApp.windows {
                    if let button = window.contentView.flatMap(statusButton) {
                        PortalAnimation.update(on: button, connected: connected, animate: motion)
                        hasOverlay = motion
                        return
                    }
                }
                hasOverlay = false
            }
    }

    private func statusButton(in view: NSView) -> NSStatusBarButton? {
        if let button = view as? NSStatusBarButton { return button }
        for child in view.subviews {
            if let button = statusButton(in: child) { return button }
        }
        return nil
    }
}

final class PortalAnimation: NSView {
    static func update(on button: NSStatusBarButton, connected: Bool, animate: Bool) {
        let existing = button.subviews.compactMap { $0 as? PortalAnimation }.first
        guard animate else {
            existing?.removeFromSuperview()
            return
        }
        let overlay = existing ?? PortalAnimation(frame: button.bounds)
        if existing == nil { button.addSubview(overlay) }
        overlay.setConnected(connected)
    }

    private let fill = CAShapeLayer()
    private let particles = CALayer()
    private let mask = CALayer()
    private let departing = CALayer()
    private var connected: Bool?

    override init(frame: NSRect) {
        super.init(frame: frame)
        autoresizingMask = [.width, .height]
        setAccessibilityElement(false)
        wantsLayer = true
        fill.bounds = CGRect(origin: .zero, size: MenuBarIcon.fillRect.size)
        fill.path = CGPath(ellipseIn: fill.bounds, transform: nil)
        layer?.addSublayer(fill)
        for dots in [particles, departing] {
            dots.bounds = CGRect(x: 0, y: 0, width: 18, height: 18)
            dots.anchorPoint = CGPoint(x: MenuBarIcon.fillRect.midX / 18, y: 0.5)
            layer?.addSublayer(dots)
        }
        mask.frame = particles.bounds
        particles.mask = mask
        departing.opacity = 0
    }

    required init?(coder: NSCoder) { nil }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    override func layout() {
        super.layout()
        let center = CGPoint(x: bounds.midX + MenuBarIcon.fillRect.midX - 9, y: bounds.midY)
        fill.position = center
        particles.position = center
        departing.position = center
    }

    private func setConnected(_ open: Bool) {
        guard connected != open else { return }
        let animated = connected != nil
        connected = open
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        defer { CATransaction.commit() }

        let current = fill.presentation() ?? fill
        let opacity = current.opacity
        let scale = current.transform
        fill.removeAllAnimations()
        fill.opacity = open ? 0.58 : 0
        let particleOpacity = particles.presentation()?.opacity ?? particles.opacity
        particles.removeAllAnimations()
        particles.opacity = open ? 1 : 0

        let duration = open ? 0.26 : 0.34
        let start = CACurrentMediaTime()
        func transition(
            _ layer: CALayer, _ key: String, from: Any, to: Any,
            during range: ClosedRange<Double> = 0...1
        ) {
            guard animated else { return }
            let change = CABasicAnimation(keyPath: key)
            change.fromValue = from
            change.toValue = to
            change.duration = duration * (range.upperBound - range.lowerBound)
            change.beginTime = start + range.lowerBound * duration
            change.fillMode = .backwards
            change.timingFunction = CAMediaTimingFunction(name: open ? .easeInEaseOut : .easeIn)
            layer.add(change, forKey: key)
        }

        if open {
            transition(fill, "opacity", from: opacity, to: fill.opacity)
            if !CATransform3DIsIdentity(scale) {
                transition(fill, "transform", from: scale, to: CATransform3DIdentity)
            }
            if let loop = Self.animation { mask.add(loop, forKey: "particles") }
            // Give the portal a 120 ms head start without shortening the particle fade.
            transition(particles, "opacity", from: 0, to: 1, during: 0.46...1.46)
        } else if animated {
            let collapsed = CATransform3DMakeScale(0, 0, 1)
            transition(fill, "transform", from: scale, to: collapsed)
            transition(fill, "opacity", from: opacity, to: 0, during: 0.85...1)

            // Finish pulling in the visible frame even if a new stream starts immediately.
            let snapshot = CALayer()
            snapshot.frame = mask.frame
            snapshot.contents = mask.presentation()?.contents
            mask.removeAllAnimations()
            departing.mask = snapshot
            transition(
                departing, "transform", from: CATransform3DIdentity, to: collapsed, during: 0...0.78
            )
            transition(departing, "opacity", from: particleOpacity, to: 0, during: 0.63...0.78)
        }
    }

    override func viewWillDraw() {
        super.viewWillDraw()
        updateTint()
    }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        updateTint()
    }

    private func updateTint() {
        effectiveAppearance.performAsCurrentDrawingAppearance {
            let pressed = (superview as? NSStatusBarButton)?.isHighlighted == true
            let tint = pressed ? NSColor.selectedMenuItemTextColor : .labelColor
            fill.fillColor = tint.cgColor
            particles.backgroundColor = tint.cgColor
            departing.backgroundColor = tint.cgColor
        }
    }

    // Render one 4.5 second loop at 12 fps. Core Animation advances it outside the app.
    private static let animation: CAKeyframeAnimation? = {
        let animation = CAKeyframeAnimation(keyPath: "contents")
        let count = 54
        let frames = (0..<count).compactMap { frame(phase: Double($0) / Double(count)) }
        guard frames.count == count else { return nil }
        animation.values = frames + frames.prefix(1)
        animation.keyTimes = (0...count).map { NSNumber(value: Double($0) / Double(count)) }
        animation.calculationMode = .discrete
        animation.duration = 4.5
        animation.repeatCount = .infinity
        return animation
    }()

    private static func frame(phase: Double) -> CGImage? {
        guard
            let context = CGContext(
                data: nil, width: 36, height: 36, bitsPerComponent: 8,
                bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
        else { return nil }
        context.scaleBy(x: 2, y: 2)
        // Stagger the starts and converge on the center as the particles speed up.
        let offsets = [-4.5, 2.8, -1.6, 4.8, -3.2, 1.2]
        for (i, offset) in offsets.enumerated() {
            let t =
                (phase + Double(i) / Double(offsets.count)).truncatingRemainder(dividingBy: 1) * 2.6
            guard t < 1 else { continue }
            let progress = t * (0.45 + 0.55 * t)
            let x = 1 + 9 * progress
            let y = 9 + offset * (1 - progress) * (1 - progress)
            let radius = 1.05 - 0.45 * progress
            context.setAlpha(0.82 * min(1, t * 4) * min(1, (1 - t) * 2.2))
            context.fillEllipse(
                in: CGRect(x: x - radius, y: y - radius, width: 2 * radius, height: 2 * radius))
        }
        return context.makeImage()
    }
}
