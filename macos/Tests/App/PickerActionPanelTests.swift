import AppKit
import Testing

@testable import TeleportMenuBar

@MainActor
struct PickerActionPanelTests {
    private let screen = CGRect(x: -1440, y: 120, width: 1440, height: 900)
    private let size = CGSize(width: 208, height: 80)

    @Test func dismissingActionsConsumesClicksAtBothPickerLevelsOnly() {
        let picker = NSWindow()
        let child = NSWindow()
        picker.addChildWindow(child, ordered: .above)
        defer { picker.removeChildWindow(child) }
        #expect(PickerActionPanel.isPickerWindow(picker, owner: picker, inSubscription: false))
        #expect(PickerActionPanel.isPickerWindow(picker, owner: child, inSubscription: true))
        #expect(PickerActionPanel.isPickerWindow(child, owner: child, inSubscription: true))
        #expect(!PickerActionPanel.isPickerWindow(picker, owner: child, inSubscription: false))
        #expect(!PickerActionPanel.isPickerWindow(NSWindow(), owner: child, inSubscription: true))
    }

    @Test func opensBelowAndToTheRightOfTheClick() {
        let click = CGPoint(x: -700, y: 700)
        let menu = PickerActionPanel.placement(at: click, size: size, in: screen)
        #expect(menu.minX == click.x + 4)
        #expect(menu.maxY == click.y - 4)
        #expect(menu.size == size)
    }

    @Test func flipsOnlyAtTheConstrainedEdge() {
        for x in [screen.minX, screen.maxX - 1] {
            for y in [screen.minY, screen.maxY - 1] {
                let click = CGPoint(x: x, y: y)
                let menu = PickerActionPanel.placement(at: click, size: size, in: screen)
                #expect(screen.contains(menu))
                #expect(menu.size == size)
                #expect(x == screen.minX ? menu.minX > x : menu.maxX < x)
                #expect(y == screen.minY ? menu.minY > y : menu.maxY < y)
            }
        }
    }
}
