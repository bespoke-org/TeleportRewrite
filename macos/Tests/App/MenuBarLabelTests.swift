import AppKit
import Testing

@testable import TeleportMenuBar

@MainActor
struct MenuBarLabelTests {
    @Test func particlesFollowConnectionChangesWithoutInterceptingClicks() throws {
        let button = NSStatusBarButton(frame: NSRect(x: 0, y: 0, width: 34, height: 22))
        button.image = MenuBarIcon.connectedRing
        for _ in 0..<3 {
            PortalAnimation.update(on: button, connected: false, animate: true)
            PortalAnimation.update(on: button, connected: true, animate: true)
            let overlays = button.subviews.compactMap { $0 as? PortalAnimation }
            try #require(overlays.count == 1)
            let overlay = overlays[0]
            #expect(overlay.hitTest(NSPoint(x: 17, y: 11)) == nil)
            #expect(button.image === MenuBarIcon.connectedRing)
            let particles = try #require(
                overlay.layer?.sublayers?.first { $0.mask?.animation(forKey: "particles") != nil })
            let mask = try #require(particles.mask)
            let loop = try #require(mask.animation(forKey: "particles") as? CAKeyframeAnimation)
            #expect(loop.repeatCount == .infinity)
            #expect(loop.values?.count == loop.keyTimes?.count)
            #expect(loop.keyTimes?.last == 1)
            #expect(particles.animation(forKey: "opacity") != nil)

            PortalAnimation.update(on: button, connected: false, animate: true)
            #expect(particles.animationKeys() == nil)
            #expect(mask.animationKeys() == nil)
            PortalAnimation.update(on: button, connected: false, animate: false)
            #expect(overlay.superview == nil)
        }
    }
}
