import AppKit
import Testing

@testable import TeleportMenuBar

@MainActor
struct MenuBarLabelTests {
    @Test func particlesNeverReplaceTheButtonOrInterceptClicks() throws {
        let button = NSStatusBarButton(frame: NSRect(x: 0, y: 0, width: 34, height: 22))
        button.image = MenuBarIcon.connected
        for _ in 0..<3 {
            PortalParticles.setVisible(true, on: button)
            PortalParticles.setVisible(true, on: button)
            let overlays = button.subviews.compactMap { $0 as? PortalParticles }
            try #require(overlays.count == 1)
            let overlay = overlays[0]
            #expect(overlay.hitTest(NSPoint(x: 17, y: 11)) == nil)
            #expect(button.image === MenuBarIcon.connected)
            let mask = try #require(overlay.layer?.sublayers?.first?.mask)
            let loop = try #require(mask.animation(forKey: "particles") as? CAKeyframeAnimation)
            #expect(loop.repeatCount == .infinity)
            #expect(loop.values?.count == loop.keyTimes?.count)
            #expect(loop.keyTimes?.last == 1)
            PortalParticles.setVisible(false, on: button)
            #expect(overlay.superview == nil)
        }
    }
}
