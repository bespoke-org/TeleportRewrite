import SwiftUI

struct MenuBarLabel: View {
    let connected: Bool
    @AppStorage("animateMenuBarIcon") private var animate = true
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        let moving = connected && animate && !reduceMotion
        Image(nsImage: connected ? MenuBarIcon.connected : MenuBarIcon.disconnected)
            .accessibilityLabel("Teleport")
            .accessibilityIdentifier("teleportStatusItem")
            .task(id: moving) {
                guard !Task.isCancelled else { return }
                // MenuBarExtra flattens its label to an image. Keep the template and native
                // click handling even if SwiftUI stops exposing the status button.
                for window in NSApp.windows {
                    if let button = window.contentView.flatMap(statusButton) {
                        PortalParticles.setVisible(moving, on: button)
                        return
                    }
                }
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

final class PortalParticles: NSView {
    static func setVisible(_ visible: Bool, on button: NSStatusBarButton) {
        if let particles = button.subviews.first(where: { $0 is PortalParticles }) {
            if !visible { particles.removeFromSuperview() }
        } else if visible {
            button.addSubview(PortalParticles(frame: button.bounds))
        }
    }

    private let particles = CALayer()

    override init(frame: NSRect) {
        super.init(frame: frame)
        autoresizingMask = [.width, .height]
        setAccessibilityElement(false)
        wantsLayer = true
        layer?.addSublayer(particles)
        let mask = CALayer()
        mask.frame = CGRect(x: 0, y: 0, width: 18, height: 18)
        particles.bounds = mask.bounds
        particles.mask = mask
        if let animation = Self.animation { mask.add(animation, forKey: "particles") }
    }

    required init?(coder: NSCoder) { nil }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    override func layout() {
        super.layout()
        particles.position = CGPoint(x: bounds.midX, y: bounds.midY)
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
            particles.backgroundColor = tint.cgColor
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
