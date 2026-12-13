import AppKit
import Testing

@testable import TeleportMenuBar

@MainActor
struct MenuBarLabelTests {
    private let button = NSStatusBarButton(frame: NSRect(x: 0, y: 0, width: 34, height: 22))

    @Test func particlesNeverReplaceTheButtonOrInterceptClicks() throws {
        button.image = MenuBarIcon.connectedRing
        for _ in 0..<3 {
            PortalAnimation.update(on: button, connected: true, animate: true)
            PortalAnimation.update(on: button, connected: true, animate: true)
            let overlays = button.subviews.compactMap { $0 as? PortalAnimation }
            try #require(overlays.count == 1)
            let overlay = overlays[0]
            #expect(overlay.hitTest(NSPoint(x: 17, y: 11)) == nil)
            #expect(button.image === MenuBarIcon.connectedRing)
            let layers = try #require(overlay.layer?.sublayers)
            #expect(layers.first?.animationKeys() == nil)
            let mask = try #require(layers.compactMap(\.mask).first)
            let loop = try #require(mask.animation(forKey: "particles") as? CAKeyframeAnimation)
            #expect(loop.repeatCount == .infinity)
            #expect(loop.values?.count == loop.keyTimes?.count)
            #expect(loop.keyTimes?.last == 1)
            PortalAnimation.update(on: button, connected: true, animate: false)
            #expect(overlay.superview == nil)
        }
    }

    @Test func rapidReversalsReplaceThePreviousTransition() throws {
        PortalAnimation.update(on: button, connected: false, animate: true)
        let overlay = try #require(button.subviews.compactMap { $0 as? PortalAnimation }.first)
        let layers = try #require(overlay.layer?.sublayers)
        let fill = try #require(layers.first as? CAShapeLayer)
        let particles = try #require(layers.first { $0.mask != nil })
        let mask = try #require(particles.mask)
        let departing = try #require(layers.last)
        #expect(fill.opacity == 0)
        #expect(fill.animationKeys() == nil)
        for i in 0..<3 {
            PortalAnimation.update(on: button, connected: true, animate: true)
            if i > 0 { #expect(departing.animation(forKey: "transform") != nil) }
            #expect(fill.opacity == 0.58)
            let opening = try #require(fill.animation(forKey: "opacity"))
            let fade = try #require(particles.animation(forKey: "opacity"))
            #expect(fade.beginTime > opening.beginTime)
            #expect(fade.beginTime < opening.beginTime + opening.duration)
            #expect(fade.fillMode == .backwards)
            #expect(mask.animation(forKey: "particles") != nil)
            PortalAnimation.update(on: button, connected: false, animate: true)
            #expect(fill.opacity == 0)
            let collapse = try #require(fill.animation(forKey: "transform"))
            let pull = try #require(departing.animation(forKey: "transform"))
            #expect(pull.duration < collapse.duration)
            #expect(particles.animation(forKey: "opacity") == nil)
            #expect(mask.animationKeys() == nil)
        }
        PortalAnimation.update(on: button, connected: false, animate: false)
        #expect(overlay.superview == nil)
    }
}
