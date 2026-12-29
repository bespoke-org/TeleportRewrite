import SwiftUI

struct MenuBarLabel: View {
    let connected: Bool
    var warning = false
    @AppStorage("animateMenuBarIcon") private var animate = true
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var hasOverlay = false

    var body: some View {
        let motion = animate && !reduceMotion && !warning
        // MenuBarExtra flattens the label to a template. Keep a complete static
        // icon if SwiftUI ever stops exposing the native button.
        let openIcon = motion && hasOverlay ? MenuBarIcon.connectedRing : MenuBarIcon.connected
        Image(
            nsImage: warning ? MenuBarIcon.blocked : connected ? openIcon : MenuBarIcon.disconnected
        )
        .accessibilityLabel(warning ? "Teleport kill switch warning" : "Teleport")
        .accessibilityIdentifier("teleportStatusItem")
        .task(id: [connected, motion]) {
            guard !Task.isCancelled else { return }
            for window in NSApp.windows {
                if let button = window.contentView.flatMap(Self.statusButton) {
                    PortalAnimation.update(on: button, connected: connected, animate: motion)
                    hasOverlay = motion
                    return
                }
            }
            hasOverlay = false
        }
    }

    static func statusButton(in view: NSView) -> NSStatusBarButton? {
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
            dots.mask = CALayer()
            dots.mask?.frame = dots.bounds
            layer?.addSublayer(dots)
        }
        departing.opacity = 0
    }

    required init?(coder: NSCoder) { nil }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    override func layout() {
        super.layout()
        let center = CGPoint(x: bounds.midX, y: bounds.midY)
        fill.position = CGPoint(x: center.x + MenuBarIcon.fillRect.midX - 9, y: center.y)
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
        fill.opacity = open ? Float(MenuBarIcon.fillOpacity) : 0
        let particleOpacity = particles.presentation()?.opacity ?? particles.opacity
        particles.removeAllAnimations()
        particles.opacity = open ? 1 : 0

        let start = CACurrentMediaTime()
        func transition(
            _ layer: CALayer, _ key: String, from: Any, to: Any,
            duration: TimeInterval = 0.26, delay: TimeInterval = 0
        ) {
            guard animated else { return }
            let change = CABasicAnimation(keyPath: key)
            change.fromValue = from
            change.toValue = to
            change.duration = duration
            change.beginTime = start + delay
            change.fillMode = .backwards
            change.timingFunction = CAMediaTimingFunction(name: open ? .easeInEaseOut : .easeIn)
            layer.add(change, forKey: key)
        }

        if open {
            transition(fill, "opacity", from: opacity, to: fill.opacity)
            if !CATransform3DIsIdentity(scale) {
                transition(fill, "transform", from: scale, to: CATransform3DIdentity)
            }
            if let loop = Self.animation?.copy() as? CAKeyframeAnimation {
                loop.beginTime = start
                particles.mask?.add(loop, forKey: "particles")
            }
            transition(particles, "opacity", from: 0, to: 1, delay: 0.3)
        } else if animated {
            let collapsed = CATransform3DMakeScale(0, 0, 1)
            transition(fill, "transform", from: scale, to: collapsed, duration: 0.5)
            transition(fill, "opacity", from: opacity, to: 0, duration: 0.074, delay: 0.426)

            // A reconnect can end before the new dots appear. Let the previous ones finish.
            let loop = particles.mask?.animation(forKey: "particles")
            particles.mask?.removeAllAnimations()
            guard particleOpacity > 0, let loop else { return }
            let elapsed = (start - loop.beginTime).truncatingRemainder(dividingBy: loop.duration)
            let frames = Double(Self.loopFrameCount)
            let phase = floor(elapsed / loop.duration * frames) / frames
            let pull = CAKeyframeAnimation(keyPath: "contents")
            pull.duration = 0.39
            pull.values = (0...24).compactMap { Self.frame(phase: phase, pull: Double($0) / 24) }
            pull.calculationMode = .discrete
            pull.beginTime = start
            departing.mask?.add(pull, forKey: "pull")
            transition(
                departing, "opacity", from: particleOpacity, to: 0, duration: 0.059, delay: 0.331)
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
    private static let loopFrameCount = 54
    private static let animation: CAKeyframeAnimation? = {
        let animation = CAKeyframeAnimation(keyPath: "contents")
        let count = loopFrameCount
        let frames = (0..<count).compactMap { frame(phase: Double($0) / Double(count)) }
        guard frames.count == count else { return nil }
        animation.values = frames + frames.prefix(1)
        animation.keyTimes = (0...count).map { NSNumber(value: Double($0) / Double(count)) }
        animation.calculationMode = .discrete
        animation.duration = 4.5
        animation.repeatCount = .infinity
        return animation
    }()

    private static func frame(phase: Double, pull: Double = 0) -> CGImage? {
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
            // Nearer dots arrive first. Keep each dot full size until its last stretch.
            let travel = min(1, pull / (1 - 0.4 * t))
            let u = travel * (0.5 + 0.5 * travel)
            let remaining = (1 - progress) * (1 - u)
            let x = (1 + 9 * progress) * (1 - u) + MenuBarIcon.fillRect.midX * u
            let y = 9 + offset * remaining * remaining
            let radius = (1.05 - 0.45 * progress) * min(1, 7 * (1 - travel))
            let alpha = 0.82 * min(1, t * 4) * min(1, (1 - t) * 2.2)
            context.setAlpha(alpha + (0.96 - alpha) * min(1, travel * 4) * min(1, alpha * 4))
            context.fillEllipse(
                in: CGRect(x: x - radius, y: y - radius, width: 2 * radius, height: 2 * radius))
        }
        return context.makeImage()
    }
}
