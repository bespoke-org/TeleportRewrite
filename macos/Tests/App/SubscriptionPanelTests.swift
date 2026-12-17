import SwiftUI
import Testing

@testable import TeleportMenuBar

@MainActor
struct SubscriptionPanelTests {
    private let screen = CGRect(x: -1440, y: 120, width: 1440, height: 900)
    private let size = CGSize(width: 298, height: 296)

    @Test func arrowFollowsTheRowWithinTheOriginalPanel() {
        let row = CGRect(x: -600, y: 600, width: 280, height: 24)
        let placement = SubscriptionPlacement(row: row, size: size, screen: screen)
        let bounds = CGRect(origin: .zero, size: size)
        for offset in [24.0, -48, 0] {
            let current = row.offsetBy(dx: 0, dy: offset)
            let shape = placement.shape(for: current)
            #expect(placement.frame.midY == row.midY)
            #expect(placement.frame.maxY - shape.tip == current.midY)
            let path = shape.path(in: bounds)
            #expect(path.contains(CGPoint(x: size.width - 1, y: shape.tip)))
            #expect(!path.contains(CGPoint(x: size.width - 1, y: shape.tip + row.height)))
        }
    }

    @Test func nearTopLeftCornerOpensOnRightAndKeepsPointingAtTheRow() {
        let row = CGRect(x: screen.minX + 10, y: screen.maxY - 80, width: 280, height: 24)
        let placement = SubscriptionPlacement(row: row, size: size, screen: screen)
        #expect(screen.contains(placement.frame))
        #expect(placement.frame.minX > row.maxX)
        let moved = row.offsetBy(dx: 0, dy: -24)
        let shape = placement.shape(for: moved)
        let path = shape.path(in: CGRect(origin: .zero, size: size))
        #expect(path.contains(CGPoint(x: 1, y: placement.frame.maxY - moved.midY)))
    }

    @Test func shortPanelDoesNotPointAtAnUnrelatedRow() {
        let row = CGRect(x: -600, y: 600, width: 280, height: 24)
        let size = CGSize(width: 298, height: 56)
        let placement = SubscriptionPlacement(row: row, size: size, screen: screen)
        let shape = placement.shape(for: row.offsetBy(dx: 0, dy: -48))
        let path = shape.path(in: CGRect(origin: .zero, size: size))
        #expect(path.boundingRect.maxX == size.width - SubscriptionShape.depth)
    }
}
