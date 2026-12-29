import SwiftUI

struct OnboardingOrb: View {
    let flight: OrbFlight
    let icon: AppIcon
    @AppStorage("animateMenuBarIcon") private var animate = true
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        ZStack {
            if let portal = NSImage(named: "Portal") {
                Image(nsImage: portal)
                    .resizable().interpolation(.high)
                    .orbColor(icon)
            }
            OrbAnchor(anchor: flight.origin, icon: icon, reduced: reduceMotion || !animate)
        }
        .frame(width: 148, height: 148)
        .accessibilityHidden(true)
        .onAppear { flight.origin.active = true }
        .onDisappear { flight.origin.active = false }
    }
}

extension View {
    fileprivate func orbColor(_ icon: AppIcon) -> some View {
        let rotation: Double =
            switch icon {
            case .ice, .graphite: 0
            case .lavender: 55
            case .lime: -108
            case .mango: -175
            case .berry: 138
            }
        return hueRotation(.degrees(rotation)).saturation(icon == .graphite ? 0.1 : 1)
    }
}

private struct OrbAnchor: NSViewRepresentable {
    let anchor: OrbView
    let icon: AppIcon
    let reduced: Bool

    func makeNSView(context: Context) -> OrbView { anchor }

    func updateNSView(_ view: OrbView, context: Context) {
        view.configure(icon: icon, reduced: reduced)
    }
}

final class OrbView: NSView {
    let body = CALayer()
    private var icon: AppIcon?
    private var reduced = false
    private(set) var poses = [CGImage]()
    var canAnimate: Bool { !reduced && poses.count == 24 }
    var active = false {
        didSet {
            if active { idle() } else { body.removeAllAnimations() }
        }
    }

    func configure(icon: AppIcon, reduced: Bool) {
        guard icon != self.icon || reduced != self.reduced else { return }
        if icon != self.icon {
            self.icon = icon
            poses = Self.poses(for: icon)
        }
        self.reduced = reduced
        if active { idle() }
    }

    // The atlas holds 21 poses turning the glass and eyes, then three blink frames.
    private static func poses(for icon: AppIcon) -> [CGImage] {
        guard let turn = NSImage(named: "Turn") else { return [] }
        let image = Image(nsImage: turn)
            .resizable().frame(width: 1512, height: 1008)
            .orbColor(icon)
        let renderer = ImageRenderer(content: image)
        renderer.scale = 1
        guard let atlas = renderer.cgImage else { return [] }
        return (0..<24).compactMap { i in
            atlas.cropping(to: CGRect(x: i % 6 * 252, y: i / 6 * 252, width: 252, height: 252))
        }
    }

    private func idle() {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        defer { CATransaction.commit() }
        wantsLayer = true
        if body.superlayer == nil { layer?.addSublayer(body) }
        body.removeAllAnimations()
        body.bounds = CGRect(x: 0, y: 0, width: 84, height: 84)
        body.contentsScale = 3
        body.shadowColor = NSColor.black.cgColor
        body.shadowOpacity = 0.12
        body.shadowRadius = 8
        body.shadowOffset = CGSize(width: 0, height: -4)
        body.contents = poses.first
        let rest = CGPoint(x: 49.5, y: 76.5)
        body.position = rest
        guard canAnimate else { return }

        let bob = CABasicAnimation(keyPath: "position.y")
        bob.fromValue = rest.y - 2
        bob.toValue = rest.y + 2
        bob.duration = 2
        bob.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
        bob.autoreverses = true
        bob.repeatCount = .infinity
        body.add(bob, forKey: "bob")

        let blink = CAKeyframeAnimation(keyPath: "contents")
        blink.calculationMode = .discrete
        blink.values = [0, 21, 22, 23, 22, 21, 0, 21, 22, 23, 22, 21, 0].map { poses[$0] }
        blink.duration = 8.6
        blink.keyTimes = [
            0.0, 2.2, 2.22, 2.24, 2.30, 2.34, 2.38, 7.1, 7.12, 7.14, 7.19, 7.23, 7.27,
        ].map {
            NSNumber(value: $0 / blink.duration)
        }
        blink.repeatCount = .infinity
        body.add(blink, forKey: "blink")
    }
}
