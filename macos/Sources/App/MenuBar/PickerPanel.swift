import SwiftUI

extension View {
    /// Use the same inset for row highlights in the native popovers and the action menu.
    func pickerPopover() -> some View {
        padding(4)
            .clipShape(
                .rect(cornerRadius: PickerPanel.popoverRadius, style: .continuous).inset(by: 5)
            )
            .font(.system(size: 13))
    }
}

/// Only the action menu needs a floating window without a popover arrow.
final class PickerPanel: NSPanel {
    // Matched visually on macOS 27. Check this panel against the native popovers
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
