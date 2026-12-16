import SwiftUI

extension EnvironmentValues {
    @Entry var isMenuRowHovered = false
}

struct MenuRowHighlight: ViewModifier {
    let isPressed: Bool
    let foreground: Color
    @Environment(\.isEnabled) private var isEnabled
    @State private var isHovered = false

    func body(content: Content) -> some View {
        let highlighted = isEnabled && (isHovered || isPressed)
        content
            .environment(\.isMenuRowHovered, isEnabled && isHovered)
            .foregroundStyle(foreground, Color.secondary)
            .background {
                if highlighted {
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .fill(Color.primary.opacity(0.1))
                        .padding(1)
                }
            }
            // Keep the entire row interactive, including the space between rounded highlights.
            .contentShape(.rect)
            .onHover { isHovered = $0 }
    }
}
