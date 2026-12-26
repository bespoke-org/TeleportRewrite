import SwiftUI

// Keep AppKit selection and keyboard handling underneath the glass highlight.
struct RuleTableGlass: NSViewRepresentable {
    let index: Int?
    let count: Int
    func makeNSView(context: Context) -> Marker { Marker() }
    func updateNSView(_ view: Marker, context: Context) {
        view.update(index: index, count: count)
    }

    final class Marker: NSView {
        private weak var table: NSTableView?
        private var mouseMonitor: Any?
        private let viewport = NSView()
        private var highlights: [NSGlassEffectView] = []
        private let fade = CAGradientLayer()
        private let separators = CAShapeLayer()
        private var index: Int?
        private var rowCount = 0
        private var revealSelection = false
        func update(index: Int?, count: Int) {
            guard self.index != index || rowCount != count else { return }
            rowCount = count
            if self.index != index { revealSelection = index != nil }
            self.index = index
            needsLayout = true
        }
        override func hitTest(_ point: NSPoint) -> NSView? { nil }
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            if let mouseMonitor {
                NSEvent.removeMonitor(mouseMonitor)
                self.mouseMonitor = nil
            }
            if window == nil {
                NotificationCenter.default.removeObserver(self)
                if table?.layer?.mask === fade { table?.layer?.mask = nil }
                table = nil
            } else {
                mouseMonitor = NSEvent.addLocalMonitorForEvents(matching: .leftMouseDown) {
                    [weak self] event in
                    self?.selectSingleRow(event)
                    return event
                }
                needsLayout = true
            }
        }

        private func selectSingleRow(_ event: NSEvent) {
            guard let table, let window, event.window === window,
                table.numberOfSelectedRows > 1,
                event.modifierFlags.isDisjoint(with: [.shift, .command, .control, .option]),
                let hit = window.contentView?.hitTest(event.locationInWindow),
                hit.isDescendant(of: table)
            else { return }
            let row = table.row(at: table.convert(event.locationInWindow, from: nil))
            guard row >= 0, table.isRowSelected(row) else { return }
            // AppKit delays this click for a possible drag. SwiftUI then drops the retained
            // row from the binding unless it sees a fresh selection.
            table.deselectAll(nil)
            table.selectRowIndexes([row], byExtendingSelection: false)
        }

        override func layout() {
            super.layout()
            if table == nil, let root = window?.contentView, let list = findTable(in: root),
                let clip = list.enclosingScrollView?.contentView
            {
                table = list
                // Each rule is a single line. Avoid retaining every visited row for automatic sizing.
                list.usesAutomaticRowHeights = false
                list.selectionHighlightStyle = .none
                viewport.wantsLayer = true
                viewport.clipsToBounds = true
                viewport.layer?.masksToBounds = true
                addSubview(viewport)
                clip.postsBoundsChangedNotifications = true
                let center = NotificationCenter.default
                // SwiftUI commits the set at mouse-up. Follow AppKit during the drag as well.
                for event in [
                    NSTableView.selectionIsChangingNotification,
                    NSTableView.selectionDidChangeNotification,
                    NSOutlineView.selectionIsChangingNotification,
                    NSOutlineView.selectionDidChangeNotification,
                ] {
                    center.addObserver(
                        self, selector: #selector(refresh), name: event, object: list)
                }
                center.addObserver(
                    self, selector: #selector(refresh), name: NSView.boundsDidChangeNotification,
                    object: clip)
            }
            if revealSelection, let table, let index, index < table.numberOfRows {
                revealSelection = false
                table.scrollRowToVisible(index)
            }
            refresh()
        }
        private func findTable(in view: NSView) -> NSTableView? {
            if let t = view as? NSTableView, let scroll = t.enclosingScrollView,
                bounds.contains(
                    convert(NSPoint(x: scroll.bounds.midX, y: scroll.bounds.midY), from: scroll))
            {
                return t
            }
            for child in view.subviews {
                if let t = findTable(in: child) { return t }
            }
            return nil
        }
        @objc private func refresh() {
            guard let table, let scroll = table.enclosingScrollView else { return }
            let clip = scroll.contentView
            // The scroll view extends under the pinned header, including during rubber-banding.
            var body = convert(clip.bounds, from: clip).intersection(bounds)
            if let header = table.headerView {
                let edge = convert(header.bounds, from: header).minY
                body.size.height = max(0, min(body.maxY, edge) - body.minY)
            }
            let visible = table.convert(body, from: self)
            let overflow = table.numberOfRows > 0
            let above = overflow ? visible.minY - table.rect(ofRow: 0).minY : 0
            let below = overflow ? table.rect(ofRow: table.numberOfRows - 1).maxY - visible.maxY : 0
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            defer { CATransaction.commit() }
            viewport.frame = body
            let rows = table.rows(in: visible)
            guard rows.location != NSNotFound, rows.length > 0 else {
                viewport.isHidden = true
                if table.layer?.mask === fade { table.layer?.mask = nil }
                return
            }
            viewport.isHidden = false
            // Include one extra row so the glass doesn't end in a rounded cap mid-range.
            let start = max(0, rows.location - 1)
            let end = min(table.numberOfRows, NSMaxRange(rows) + 1)
            let selected = table.selectedRowIndexes.intersection(IndexSet(integersIn: start..<end))
            let cuts = CGMutablePath()
            func hideSeparator(after row: Int) {
                let y = table.rect(ofRow: row).maxY - visible.minY
                cuts.addRect(CGRect(x: 0, y: y - 1, width: visible.width, height: 1))
            }
            let lastRow = table.numberOfRows - 1
            if NSLocationInRange(lastRow, rows), !selected.contains(lastRow) {
                hideSeparator(after: lastRow)
            }
            var used = 0
            for range in selected.rangeView {
                if used == highlights.count {
                    let glass = NSGlassEffectView()
                    viewport.addSubview(glass)
                    highlights.append(glass)
                }
                let first = table.rect(ofRow: range.lowerBound)
                let last = table.rect(ofRow: range.upperBound - 1)
                let highlight = highlights[used]
                highlight.cornerRadius = first.height / 2
                highlight.frame = viewport.convert(first.union(last), from: table).insetBy(
                    dx: 8, dy: 0)
                used += 1
                // AppKit still draws a one-point hairline inside contiguous selections.
                for row in range.dropLast() { hideSeparator(after: row) }
            }
            while highlights.count > used { highlights.removeLast().removeFromSuperview() }
            if above > 0 || below > 0 || !cuts.isEmpty, visible.height > 36, let layer = table.layer
            {
                let solid = NSColor.black.cgColor
                func edge(_ hidden: CGFloat) -> CGColor {
                    NSColor.black.withAlphaComponent(1 - 0.88 * min(1, max(0, hidden / 12))).cgColor
                }
                fade.frame = visible
                fade.startPoint = CGPoint(x: 0.5, y: 0)
                fade.endPoint = CGPoint(x: 0.5, y: 1)
                let length = 16 / visible.height
                fade.locations = [0, NSNumber(value: length), NSNumber(value: 1 - length), 1]
                fade.colors = [edge(above), solid, solid, edge(below)]
                if cuts.isEmpty {
                    fade.mask = nil
                } else {
                    separators.frame = fade.bounds
                    cuts.addRect(fade.bounds)
                    separators.fillRule = .evenOdd
                    separators.path = cuts
                    fade.mask = separators
                }
                if layer.mask !== fade { layer.mask = fade }
            } else if table.layer?.mask === fade {
                table.layer?.mask = nil
            }
        }
    }
}
