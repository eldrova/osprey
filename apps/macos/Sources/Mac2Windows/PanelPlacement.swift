import AppKit

/// Where the panel goes, in screen coordinates. The sketch hangs it 6 points below the menu bar
/// with the icon 26 points in from its right edge.
enum PanelPlacement {
    static let gap: CGFloat = 6
    static let iconInset: CGFloat = 26
    static let screenMargin: CGFloat = 12

    static func frame(size: NSSize, icon: NSRect, visible: NSRect) -> NSRect {
        let left = icon.midX + iconInset - size.width
        let lowest = visible.minX + screenMargin
        let highest = visible.maxX - screenMargin - size.width
        let top = min(icon.minY, visible.maxY) - gap
        return NSRect(
            x: max(lowest, min(left, highest)),
            y: top - size.height,
            width: size.width,
            height: size.height)
    }
}
