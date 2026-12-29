import SwiftUI

final class OrbFlight {
    let origin = OrbView()
    private var busy = false

    func fly(icon: AppIcon, reduced: Bool, closing: Bool = false) {
        guard !busy, let source = origin.window else { return }
        // Closing the window can synchronously ask us to fly again via willClose.
        busy = !closing
        func finish() {
            if !closing { source.close() }
            busy = false
        }

        let rest = (origin.body.presentation() ?? origin.body).position
        guard let screen = source.screen, let (button, target) = destination(on: screen) else {
            finish()
            return
        }
        let point = source.convertPoint(toScreen: origin.convert(rest, to: nil))
        guard !reduced, origin.canAnimate, screen.frame.contains(point) else {
            finish()
            highlight(button)
            return
        }

        let box = CGRect(origin: point, size: .zero).union(target)
            .insetBy(dx: -96, dy: -96).intersection(screen.frame)
        let panel = NSPanel(
            contentRect: box, styleMask: [.borderless, .nonactivatingPanel], backing: .buffered,
            defer: false)
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.level = .popUpMenu
        panel.hasShadow = false
        panel.ignoresMouseEvents = true
        panel.hidesOnDeactivate = false
        panel.isReleasedWhenClosed = false
        let canvas = NSView(frame: CGRect(origin: .zero, size: box.size))
        canvas.wantsLayer = true
        panel.contentView = canvas
        animate(
            in: canvas, from: CGPoint(x: point.x - box.minX, y: point.y - box.minY),
            to: CGPoint(x: target.midX - box.minX + 1, y: target.midY - box.minY),
            rest: rest, tint: icon.flightTint, closing: closing)
        panel.orderFrontRegardless()
        panel.displayIfNeeded()
        CATransaction.flush()

        // The overlay outlives the source window, including when AppKit is already closing it.
        Task {
            if closing {
                try? await Task.sleep(for: .milliseconds(480))
            } else {
                try? await Task.sleep(for: .milliseconds(170))
                await NSAnimationContext.runAnimationGroup { context in
                    context.duration = 0.42
                    source.animator().alphaValue = 0
                }
                finish()
                source.alphaValue = 1
            }
            try? await Task.sleep(for: .milliseconds(1210))
            panel.close()
            guard let (current, rect) = destination(on: screen), current === button,
                abs(rect.midX - target.midX) < 4
            else { return }
            highlight(button)
        }
    }

    private func destination(on screen: NSScreen) -> (NSStatusBarButton, CGRect)? {
        // Look only in our own windows. Never project a menu bar position onto another display.
        let options = NSApp.currentSystemPresentationOptions
        guard options.intersection([.hideMenuBar, .autoHideMenuBar]).isEmpty else { return nil }
        for window in NSApp.windows where window.screen == screen && window.isVisible {
            guard let button = window.contentView.flatMap(MenuBarLabel.statusButton),
                window.alphaValue > 0, button.alphaValue > 0,
                !button.isHiddenOrHasHiddenAncestor, !button.visibleRect.isEmpty
            else { continue }
            let rect = window.convertToScreen(button.convert(button.bounds, to: nil))
            guard screen.frame.contains(CGPoint(x: rect.midX, y: rect.midY)),
                abs(screen.frame.maxY - rect.maxY) < 6, screen.visibleFrame.maxY <= rect.midY
            else { continue }
            return (button, rect)
        }
        return nil
    }

    private func highlight(_ button: NSStatusBarButton) {
        guard !button.isHighlighted else { return }
        button.highlight(true)
        Task {
            try? await Task.sleep(for: .milliseconds(470))
            button.highlight(false)
        }
    }

    private func animate(
        in canvas: NSView, from start: CGPoint, to end: CGPoint, rest: CGPoint, tint: NSColor,
        closing: Bool
    ) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        defer { CATransaction.commit() }
        let sprite = CALayer()
        sprite.bounds = origin.body.bounds
        sprite.contentsScale = origin.body.contentsScale
        sprite.contents = origin.poses.first
        sprite.position = end
        sprite.shadowColor = tint.cgColor
        sprite.shadowRadius = 9
        sprite.shadowOpacity = 0.55
        sprite.shadowOffset = .zero

        let path = CGMutablePath()
        path.move(to: start)
        let distance = end.x - start.x
        path.addCurve(
            to: end, control1: CGPoint(x: start.x + distance * 0.32, y: start.y - 52),
            control2: CGPoint(x: end.x - distance * 0.08, y: end.y - 152))
        let motion = CAKeyframeAnimation(keyPath: "position")
        motion.path = path
        motion.calculationMode = .paced
        let scale = CAKeyframeAnimation(keyPath: "transform.scale")
        scale.values = [1, 0.94, 0.75, 0.52, 0.27, 0.13, 0]
        scale.keyTimes = [0, 0.23, 0.45, 0.70, 0.9, 0.98, 1]
        let spin = CAKeyframeAnimation(keyPath: "transform.rotation")
        let side: CGFloat = distance >= 0 ? 1 : -1
        spin.values = [0.0, -0.10, 0.23, 0.58, 0.84].map { $0 * side }

        let turnTime = CACurrentMediaTime() + (closing ? 0.06 : 0.035)
        turn(sprite, at: turnTime, right: distance > 0, rest: rest, closing: closing)
        let startTime = turnTime + 0.25
        let ease = CAMediaTimingFunction(controlPoints: 0.32, 0, 0.58, 1)
        func travel(_ layer: CALayer, _ animations: [CAKeyframeAnimation], delay: Double = 0) {
            for animation in animations {
                animation.beginTime = startTime + delay
                animation.duration = 1.08
                animation.timingFunction = ease
                animation.fillMode = .both
                animation.isRemovedOnCompletion = layer !== sprite
                layer.add(animation, forKey: animation.keyPath)
            }
        }

        // Short delayed washes of light share the Orb’s path and clock.
        let spread = CAKeyframeAnimation(keyPath: "transform.scale")
        spread.values = [1, 0.96, 0.77, 0.55, 0.36, 0.22, 0.15]
        spread.keyTimes = scale.keyTimes
        let pulse = CAKeyframeAnimation(keyPath: "opacity")
        pulse.keyTimes = [0, 0.20, 0.52, 0.83, 0.96, 1]
        for index in 1...18 {
            let age = CGFloat(index) / 19
            let glow = CAGradientLayer()
            glow.type = .radial
            glow.startPoint = CGPoint(x: 0.5, y: 0.5)
            glow.endPoint = CGPoint(x: 1, y: 1)
            glow.colors = [
                tint.cgColor, tint.withAlphaComponent(0.52).cgColor,
                tint.withAlphaComponent(0).cgColor,
            ]
            glow.locations = [0, 0.38, 1]
            let size = 96 - 64 * age
            glow.bounds = CGRect(x: 0, y: 0, width: size, height: size)
            glow.opacity = 0
            pulse.values = [0, 0.21, 0.26, 0.29, 0.20, 0].map { $0 * (1 - age) }
            travel(glow, [motion, spread, pulse], delay: age * 0.205)
            canvas.layer?.addSublayer(glow)
        }
        canvas.layer?.addSublayer(sprite)
        travel(sprite, [motion, scale, spin])
    }

    private func turn(
        _ sprite: CALayer, at time: CFTimeInterval, right: Bool, rest: CGPoint, closing: Bool
    ) {
        let turn = CAKeyframeAnimation(keyPath: "contents")
        turn.calculationMode = .discrete
        turn.values = Array(origin.poses.prefix(right ? 21 : 1))
        turn.beginTime = time
        turn.duration = 0.34
        turn.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
        turn.fillMode = .both
        turn.isRemovedOnCompletion = false
        sprite.add(turn, forKey: "turn")
        if !closing {
            // Share the presentation position, frames and clock across both windows during handoff.
            origin.active = false
            origin.body.position = rest
            origin.body.add(turn, forKey: "turn")
            let swap = CABasicAnimation(keyPath: "opacity")
            swap.duration = 0.001
            swap.fillMode = .both
            swap.isRemovedOnCompletion = false
            swap.beginTime = time + 0.12
            swap.fromValue = 0
            swap.toValue = 1
            sprite.add(swap, forKey: "show")
            swap.fromValue = 1
            swap.toValue = 0
            origin.body.add(swap, forKey: "hide")
        }
        let light = CABasicAnimation(keyPath: "shadowOpacity")
        light.fromValue = 0
        light.toValue = 0.55
        light.fillMode = .both
        light.duration = 0.19
        light.beginTime = time + 0.13
        sprite.add(light, forKey: "glow")
    }
}

extension AppIcon {
    // Midtone from the glass face, independent of the system accent.
    fileprivate var flightTint: NSColor {
        switch self {
        case .ice: NSColor(srgbRed: 79 / 255, green: 157 / 255, blue: 243 / 255, alpha: 1)
        case .lavender: NSColor(srgbRed: 145 / 255, green: 91 / 255, blue: 225 / 255, alpha: 1)
        case .lime: NSColor(srgbRed: 143 / 255, green: 198 / 255, blue: 78 / 255, alpha: 1)
        case .mango: NSColor(srgbRed: 233 / 255, green: 134 / 255, blue: 62 / 255, alpha: 1)
        case .berry: NSColor(srgbRed: 218 / 255, green: 78 / 255, blue: 125 / 255, alpha: 1)
        case .graphite: NSColor(srgbRed: 115 / 255, green: 127 / 255, blue: 150 / 255, alpha: 1)
        }
    }
}
