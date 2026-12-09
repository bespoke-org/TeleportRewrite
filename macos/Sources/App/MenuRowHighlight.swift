import SwiftUI

struct MenuRowHighlight<S: Shape>: ViewModifier {
    let shape: S
    var isPressed = false
    var foreground: Color = .primary
    @Environment(\.isEnabled) private var isEnabled
    @State private var isHovered = false

    func body(content: Content) -> some View {
        let highlighted = isEnabled && (isHovered || isPressed)
        let selectedText = Color(nsColor: .selectedMenuItemTextColor)
        content
            .foregroundStyle(
                highlighted ? selectedText : foreground,
                highlighted ? selectedText : Color.secondary
            )
            .background {
                shape.fill(highlighted ? Color(nsColor: .controlAccentColor) : .clear)
            }
            .contentShape(shape)
            .onHover { isHovered = $0 }
    }
}
