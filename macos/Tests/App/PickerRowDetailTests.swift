import SwiftUI
import Testing

@testable import TeleportMenuBar

@MainActor
struct PickerRowDetailTests {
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
