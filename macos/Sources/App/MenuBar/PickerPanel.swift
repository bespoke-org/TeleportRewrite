import SwiftUI

extension View {
    /// Clip row highlights to the same inset in the native picker and both child panels.
    func pickerPopover() -> some View {
        padding(4)
            .clipShape(
                .rect(cornerRadius: PickerPanel.popoverRadius, style: .continuous).inset(by: 5)
            )
            .font(.system(size: 13))
    }
}

/// The main server list uses a SwiftUI popover. Its subscription and action panels
/// share this transparent window so SwiftUI can draw system glass in different shapes.
final class PickerPanel: NSPanel {
    // Matched visually on macOS 27. Check both panels against the native popover
    // when the system appearance changes. The smaller action menu has tighter corners.
    nonisolated static let popoverRadius: CGFloat = 20
    static let actionRadius: CGFloat = 16

    override var canBecomeKey: Bool { true }

    init(frame: CGRect, host: NSView, parent: NSWindow) {
        super.init(
            contentRect: frame, styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered, defer: false)
        isOpaque = false
        backgroundColor = .clear
        hasShadow = true
        contentView = host
        appearance = parent.effectiveAppearance
        parent.addChildWindow(self, ordered: .above)
    }

    func hide() {
        delegate = nil
        parent?.removeChildWindow(self)
        orderOut(nil)
    }
}
