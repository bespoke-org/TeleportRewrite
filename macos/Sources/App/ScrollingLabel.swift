import SwiftUI

struct ScrollingLabel: View {
    let text: String
    let active: Bool
    var hint: String? = nil
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var textWidth: CGFloat = 0
    @State private var visibleWidth: CGFloat = 0

    var body: some View {
        let label = Text(verbatim: text)
        let overflow = max(0, textWidth - visibleWidth)
        let scrolling = active && !reduceMotion && overflow > 0
        ViewThatFits(in: .horizontal) {
            label.help(hint ?? "")
            label.fixedSize()
                .onGeometryChange(for: CGFloat.self, of: \.size.width) { textWidth = $0 }
                .frame(minWidth: 0, maxWidth: .infinity, alignment: .leading)
                .onGeometryChange(for: CGFloat.self, of: \.size.width) { visibleWidth = $0 }
                .keyframeAnimator(initialValue: CGFloat.zero, repeating: scrolling) {
                    view, offset in
                    view.offset(x: -offset)
                        .mask(Self.fade(left: offset, right: overflow - offset))
                } keyframes: { _ in
                    let duration = overflow / 62
                    LinearKeyframe(0, duration: 0.45)
                    LinearKeyframe(overflow, duration: duration)
                    LinearKeyframe(overflow, duration: 1)
                    LinearKeyframe(0, duration: duration)
                }
                // Hover can reveal the actions button after the animation starts.
                // Restart with the new distance and reset on exit.
                .id(scrolling ? overflow : 0)
                .help(hint ?? (reduceMotion ? text : ""))
        }
        .lineLimit(1)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(label)
    }

    private nonisolated static func fade(left: CGFloat, right: CGFloat) -> LinearGradient {
        func edge(_ hidden: CGFloat) -> Color {
            .black.opacity(1 - min(1, max(0, hidden / 12)))
        }
        return LinearGradient(
            stops: [
                .init(color: edge(left), location: 0),
                .init(color: .black, location: 0.1),
                .init(color: .black, location: 0.9),
                .init(color: edge(right), location: 1),
            ],
            startPoint: .leading, endPoint: .trailing
        )
    }
}
