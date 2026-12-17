import SwiftUI
import Testing

@testable import TeleportMenuBar

@MainActor
struct PickerRowDetailTests {
    @Test func clickPastEllipsisOpensActionsInsteadOfSelectingServer() throws {
        var selected = false
        var openedActions = false
        let row = PickerRow(
            name: "Oslo", selected: false, busy: false, detail: nil, height: 24,
            open: { _ in selected = true }, showActions: { _ in openedActions = true })
        let bounds = NSRect(x: 0, y: 0, width: 280, height: 24)
        let window = NSWindow(
            contentRect: bounds, styleMask: .borderless, backing: .buffered, defer: false)
        window.contentView = NSHostingView(rootView: row)
        // SwiftUI routes clicks only after the window is ordered on screen.
        window.alphaValue = 0
        window.ignoresMouseEvents = true
        window.orderFront(nil)
        defer { window.orderOut(nil) }
        window.contentView?.layoutSubtreeIfNeeded()

        for type in [NSEvent.EventType.leftMouseDown, .leftMouseUp] {
            let event = try #require(
                NSEvent.mouseEvent(
                    with: type, location: NSPoint(x: bounds.maxX - 2, y: bounds.midY),
                    modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
                    windowNumber: window.windowNumber, context: nil, eventNumber: 1,
                    clickCount: 1, pressure: 1))
            window.sendEvent(event)
        }
        #expect(openedActions)
        #expect(!selected)
    }

    @Test func copiedLabelKeepsActionTargetUntilPointerLeaves() {
        let host = NSHostingView(
            rootView: PickerRowDetail(
                busy: false, label: "Copied", hovered: true, width: .constant(0)))
        let copiedWidth = host.fittingSize.width
        #expect(copiedWidth > 0)

        host.rootView = PickerRowDetail(
            busy: false, label: nil, hovered: true, width: .constant(copiedWidth))
        #expect(host.fittingSize.width == copiedWidth)

        host.rootView = PickerRowDetail(
            busy: false, label: nil, hovered: false, width: .constant(copiedWidth))
        #expect(host.fittingSize.width == 0)
    }
}
