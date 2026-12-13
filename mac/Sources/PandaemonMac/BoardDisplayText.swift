import AppKit
import SwiftUI

// An AppKit-backed label makes the exact displayed string inspectable in a
// hosted window even when SwiftUI's virtual accessibility tree isn't available.
struct BoardDisplayText: NSViewRepresentable {
    final class Field: NSTextField {
        override func hitTest(_ point: NSPoint) -> NSView? {
            isSelectable ? super.hitTest(point) : nil
        }
    }

    let text: String
    let style: NSFont.TextStyle
    let color: NSColor
    let selectable: Bool
    let monospaced: Bool

    init(_ text: String, style: NSFont.TextStyle = .body, color: NSColor = .labelColor,
         selectable: Bool = false, monospaced: Bool = false) {
        self.text = text
        self.style = style
        self.color = color
        self.selectable = selectable
        self.monospaced = monospaced
    }

    func makeNSView(context: Context) -> Field {
        let field = Field(frame: .zero)
        field.isEditable = false
        field.isBordered = false
        field.drawsBackground = false
        field.lineBreakMode = .byWordWrapping
        field.maximumNumberOfLines = 0
        return field
    }

    func updateNSView(_ field: Field, context: Context) {
        field.stringValue = text
        let font = NSFont.preferredFont(forTextStyle: style, options: [:])
        field.font = monospaced ? .monospacedSystemFont(ofSize: font.pointSize, weight: .regular) : font
        field.textColor = color
        field.isSelectable = selectable
    }

    func sizeThatFits(_ proposal: ProposedViewSize, nsView: Field, context: Context) -> CGSize? {
        guard let cell = nsView.cell else { return nil }
        let width = min(proposal.width ?? .infinity, ceil(cell.cellSize.width))
        let size = cell.cellSize(forBounds: CGRect(x: 0, y: 0, width: width, height: .greatestFiniteMagnitude))
        return CGSize(width: width, height: ceil(size.height))
    }
}
