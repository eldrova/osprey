import AppKit

/// Sizes from docs/ui-sketch.html for macOS. CSS line boxes are 1.45 times the text size.
enum Metrics {
    static let panelWidth: CGFloat = 340
    static let panelRadius: CGFloat = 16
    static let padding: CGFloat = 14
    static let headHeight: CGFloat = 26
    static let headGap: CGFloat = 10
    static let rowHeight: CGFloat = 54
    static let rowGap: CGFloat = 2
    static let rowInset: CGFloat = 8
    static let rowRadius: CGFloat = 10
    static let avatar: CGFloat = 38
    static let avatarIcon: CGFloat = 20
    static let avatarGap: CGFloat = 11
    static let line: CGFloat = 18.85
    /// 52.85 in the sketch. A browser snaps that to the pixel grid, and this must be whole for
    /// the same reason: everything below it would otherwise sit between pixels.
    static let dropHeight: CGFloat = 53
    static let blockGap: CGFloat = 10
    static let buttonHeight: CGFloat = 30
    static let buttonRadius: CGFloat = 8
    static let buttonGap: CGFloat = 8
    static let buttonIcon: CGFloat = 15
    static let buttonIconGap: CGFloat = 6
    static let footPadding: CGFloat = 8
    static let switchSize = NSSize(width: 30, height: 18)
    /// The 1.45 line box of the sub font.
    static let subLine: CGFloat = 17.34
    /// `PeerTable.limit` is 64 and anyone on the network can advertise, so the list scrolls.
    static let visibleRows = 5
}

enum Fonts {
    static let title = NSFont.systemFont(ofSize: 13, weight: .semibold)
    static let name = NSFont.systemFont(ofSize: 13, weight: .medium)
    static let body = NSFont.systemFont(ofSize: 13)
    static let sub = NSFont.systemFont(ofSize: 11.96)
}

/// One whole panel's content. Under Reduce Transparency it paints the panel itself. The material
/// stays behind it, masked to the same corners.
class PanelSurface: NSView {
    let solid: Bool
    /// Runs after each draw, for the time-to-show check in `--self-test`.
    var onDraw: (() -> Void)?

    init(solid: Bool) {
        self.solid = solid
        super.init(frame: NSRect(x: 0, y: 0, width: Metrics.panelWidth, height: 0))
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("not used")
    }

    override var isFlipped: Bool { true }

    /// The view that takes the keyboard when this goes on show.
    var keyTarget: NSView? { nil }

    /// What lies between the panel's fill and its edge.
    func drawContent() {}

    override func draw(_ dirtyRect: NSRect) {
        if solid {
            Palette.panelSolid.setFill()
            NSBezierPath(
                roundedRect: bounds, xRadius: Metrics.panelRadius, yRadius: Metrics.panelRadius
            ).fill()
        }
        drawContent()

        // The bright inner edge of the sketch's panel.
        let edge = NSBezierPath(
            roundedRect: bounds.insetBy(dx: 0.25, dy: 0.25),
            xRadius: Metrics.panelRadius - 0.25,
            yRadius: Metrics.panelRadius - 0.25)
        edge.lineWidth = 0.5
        Palette.panelEdge.setStroke()
        edge.stroke()
        onDraw?()
    }
}

/// Fills and borders are drawn in `draw(_:)`, not set on layers, because the PNG renderer does
/// not see layer properties.
class PanelElement: NSView {
    init(frame: NSRect, role: NSAccessibility.Role, label: String) {
        super.init(frame: frame)
        setAccessibilityElement(true)
        setAccessibilityRole(role)
        setAccessibilityLabel(label)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("not used")
    }

    override var isFlipped: Bool { true }
}

/// Something a person can press. With no `onPress` it stays inert and shows no hover, as in a
/// render.
class PanelControl: PanelElement {
    var onPress: (() -> Void)?
    private(set) var isHovered = false
    var isPressed = false {
        didSet { needsDisplay = true }
    }

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        trackingAreas.forEach(removeTrackingArea)
        guard onPress != nil else { return }
        addTrackingArea(
            NSTrackingArea(
                rect: .zero,
                options: [.mouseEnteredAndExited, .activeAlways, .inVisibleRect],
                owner: self))
    }

    override func mouseEntered(with event: NSEvent) {
        isHovered = true
        needsDisplay = true
    }

    override func mouseExited(with event: NSEvent) {
        isHovered = false
        needsDisplay = true
    }

    /// `mouseUp` reaches this view only if `mouseDown` was taken here.
    override func mouseDown(with event: NSEvent) {
        isPressed = onPress != nil
    }

    override func mouseDragged(with event: NSEvent) {
        isPressed = onPress != nil && contains(event)
    }

    override func mouseUp(with event: NSEvent) {
        isPressed = false
        if contains(event) {
            onPress?()
        }
    }

    private func contains(_ event: NSEvent) -> Bool {
        bounds.contains(convert(event.locationInWindow, from: nil))
    }

    /// Read at each draw, so a change in System Settings holds at the next press. A test sets it.
    static var reduceMotion: () -> Bool = {
        NSWorkspace.shared.accessibilityDisplayShouldReduceMotion
    }

    /// Whether a press scales the control now. Reduce Motion removes the scale, as the sketch's
    /// `prefers-reduced-motion` rule does.
    var scalesOnPress: Bool { isPressed && !Self.reduceMotion() }

    /// The sketch's `:active`. It answers on the press itself, so it does not animate.
    func drawPressable(_ body: () -> Void) {
        guard scalesOnPress else { return body() }
        let scale = NSAffineTransform()
        scale.translateX(by: bounds.midX, yBy: bounds.midY)
        scale.scale(by: 0.97)
        scale.translateX(by: -bounds.midX, yBy: -bounds.midY)
        NSGraphicsContext.saveGraphicsState()
        scale.concat()
        body()
        NSGraphicsContext.restoreGraphicsState()
    }

    override func accessibilityPerformPress() -> Bool {
        guard let onPress else { return false }
        onPress()
        return true
    }
}

extension String {
    /// Draws one truncated line, centred in the height of `rect`. The half point up matches
    /// where the browser put the sketch's text.
    ///
    /// Nothing leaves `rect`, because a peer's name can stack marks far above its line. Both
    /// languages read left to right, so the direction is fixed, and a name in a right-to-left
    /// script stays at the left edge with every other name.
    func draw(
        in rect: NSRect,
        font: NSFont,
        color: NSColor,
        alignment: NSTextAlignment = .left,
        tracking: CGFloat = 0
    ) {
        let style = NSMutableParagraphStyle()
        style.alignment = alignment
        style.baseWritingDirection = .leftToRight
        style.lineBreakMode = .byTruncatingTail
        let text = NSAttributedString(
            string: self,
            attributes: [
                .font: font,
                .foregroundColor: color,
                .paragraphStyle: style,
                .kern: tracking,
            ])
        let height = ceil(font.ascender - font.descender + font.leading)
        let box = NSRect(
            x: rect.minX,
            y: rect.minY + (rect.height - height) / 2 - 0.5,
            width: rect.width,
            height: height)
        NSGraphicsContext.saveGraphicsState()
        NSBezierPath.clip(rect)
        text.draw(with: box, options: [.usesLineFragmentOrigin, .truncatesLastVisibleLine])
        NSGraphicsContext.restoreGraphicsState()
    }

    func width(font: NSFont) -> CGFloat {
        ceil((self as NSString).size(withAttributes: [.font: font]).width)
    }

    /// Text on as many lines as `width` needs, for our own strings only.
    private func wrapped(
        font: NSFont, color: NSColor, lineHeight: CGFloat, alignment: NSTextAlignment = .center
    ) -> NSAttributedString {
        let style = NSMutableParagraphStyle()
        style.alignment = alignment
        style.baseWritingDirection = .leftToRight
        style.minimumLineHeight = lineHeight
        style.maximumLineHeight = lineHeight
        return NSAttributedString(
            string: self,
            attributes: [.font: font, .foregroundColor: color, .paragraphStyle: style])
    }

    func wrappedHeight(width: CGFloat, font: NSFont, lineHeight: CGFloat) -> CGFloat {
        ceil(
            wrapped(font: font, color: .black, lineHeight: lineHeight).boundingRect(
                with: NSSize(width: width, height: .greatestFiniteMagnitude),
                options: [.usesLineFragmentOrigin]
            ).height)
    }

    func drawWrapped(
        in rect: NSRect,
        font: NSFont,
        color: NSColor,
        lineHeight: CGFloat,
        alignment: NSTextAlignment = .center
    ) {
        wrapped(font: font, color: color, lineHeight: lineHeight, alignment: alignment).draw(
            with: rect, options: [.usesLineFragmentOrigin])
    }

    /// Peer text on at most `lines` lines, cut with an ellipsis. Like `draw`, nothing leaves
    /// `rect`, which comes from `linesHeight`.
    func drawLines(in rect: NSRect, font: NSFont, color: NSColor, lineHeight: CGFloat) {
        NSGraphicsContext.saveGraphicsState()
        NSBezierPath.clip(rect)
        wrapped(font: font, color: color, lineHeight: lineHeight, alignment: .left).draw(
            with: rect, options: [.usesLineFragmentOrigin, .truncatesLastVisibleLine])
        NSGraphicsContext.restoreGraphicsState()
    }

    func linesHeight(width: CGFloat, font: NSFont, lineHeight: CGFloat, lines: Int) -> CGFloat {
        min(
            wrappedHeight(width: width, font: font, lineHeight: lineHeight),
            ceil(lineHeight * CGFloat(lines)))
    }
}

/// A small icon alone, such as the gear in the head of a panel.
final class IconButton: PanelControl {
    private let icon: Icon

    init(frame: NSRect, icon: Icon, label: String) {
        self.icon = icon
        super.init(frame: frame, role: .button, label: label)
    }

    override func draw(_ dirtyRect: NSRect) {
        let size: CGFloat = 16
        icon.draw(
            in: NSRect(
                x: (bounds.width - size) / 2,
                y: (bounds.height - size) / 2,
                width: size,
                height: size),
            color: Palette.mute)
    }
}

/// A device, or the add-device row with its dashed circle.
final class DeviceRow: PanelControl {
    /// The dot before a device's detail line.
    enum Mark {
        case ready
        case unpaired
    }

    private let icon: Icon
    private let name: String
    private let detail: String
    /// Nil for the add-device row.
    private let mark: Mark?
    /// The device a drop goes to, marked only when there are several to tell apart.
    private let selected: Bool

    /// False for the add-device row.
    var isDevice: Bool { mark != nil }

    init(
        frame: NSRect, icon: Icon, name: String, detail: String, mark: Mark?, selected: Bool = false
    ) {
        self.icon = icon
        self.name = name
        self.detail = detail
        self.mark = mark
        self.selected = selected
        super.init(frame: frame, role: .button, label: "\(name), \(detail)")
        setAccessibilitySelected(selected)
    }

    override func draw(_ dirtyRect: NSRect) {
        drawPressable(drawRow)
    }

    private func drawRow() {
        if selected || isHovered {
            (selected ? Palette.accentSoft : Palette.hover).setFill()
            NSBezierPath(
                roundedRect: bounds, xRadius: Metrics.rowRadius, yRadius: Metrics.rowRadius
            ).fill()
        }
        let top = (bounds.height - Metrics.avatar) / 2
        let circle = NSRect(
            x: Metrics.rowInset, y: top, width: Metrics.avatar, height: Metrics.avatar)
        if mark == nil {
            let ring = NSBezierPath(ovalIn: circle.insetBy(dx: 0.5, dy: 0.5))
            ring.lineWidth = 1
            ring.setLineDash([3, 3], count: 2, phase: 0)
            Palette.mute.setStroke()
            ring.stroke()
        } else {
            Palette.control.setFill()
            NSBezierPath(ovalIn: circle).fill()
        }
        let inset = (Metrics.avatar - Metrics.avatarIcon) / 2
        icon.draw(
            in: circle.insetBy(dx: inset, dy: inset),
            color: mark == nil ? Palette.mute : Palette.ink)

        let textX = circle.maxX + Metrics.avatarGap
        let textWidth = bounds.width - textX - Metrics.rowInset
        let lines = (bounds.height - 2 * Metrics.line) / 2
        name.draw(
            in: NSRect(x: textX, y: lines - 0.5, width: textWidth, height: Metrics.line),
            font: Fonts.name,
            color: Palette.ink)

        var detailX = textX
        let detailY = lines + Metrics.line
        if let mark {
            let dot: CGFloat = 6
            (mark == .ready ? Palette.ok : Palette.mute).setFill()
            NSBezierPath(
                ovalIn: NSRect(
                    x: detailX,
                    y: detailY + (Metrics.line - dot) / 2,
                    width: dot,
                    height: dot)
            ).fill()
            detailX += dot + 5
        }
        detail.draw(
            in: NSRect(
                x: detailX,
                y: detailY + 0.5,
                width: textX + textWidth - detailX,
                height: Metrics.line),
            font: Fonts.sub,
            color: Palette.mute)
    }
}

/// Rows top down in a plain view while they fit, and in a scroll view past `Metrics.visibleRows`.
enum RowColumn {
    /// Holds the rows, whose frames it sets.
    private final class List: NSView {
        override var isFlipped: Bool { true }
    }

    static let step = Metrics.rowHeight + Metrics.rowGap

    static func height(rows: Int) -> CGFloat {
        CGFloat(rows) * step - Metrics.rowGap
    }

    static func view(_ rows: [NSView], y: CGFloat, width: CGFloat) -> NSView {
        let list = List(frame: NSRect(x: 0, y: 0, width: width, height: height(rows: rows.count)))
        for (index, row) in rows.enumerated() {
            row.frame = NSRect(
                x: 0, y: CGFloat(index) * step, width: width, height: Metrics.rowHeight)
            list.addSubview(row)
        }
        guard rows.count > Metrics.visibleRows else {
            list.setFrameOrigin(NSPoint(x: Metrics.padding, y: y))
            return list
        }
        let scroll = NSScrollView(
            frame: NSRect(
                x: Metrics.padding, y: y, width: width, height: height(rows: Metrics.visibleRows)))
        scroll.drawsBackground = false
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        scroll.scrollerStyle = .overlay
        scroll.documentView = list
        return scroll
    }
}

/// Stands where the device rows would, when there are none. The sketch has no such state, so it
/// takes the sketch's centred title and sub line, from its pairing view.
final class EmptyNotice: PanelElement {
    private let title: String
    private let hint: String

    init(y: CGFloat, width: CGFloat, title: String, hint: String) {
        self.title = title
        self.hint = hint
        let hintHeight = hint.wrappedHeight(
            width: width - 2 * Metrics.rowInset, font: Fonts.sub, lineHeight: Metrics.subLine)
        super.init(
            frame: NSRect(
                x: Metrics.padding,
                y: y,
                width: width,
                height: ceil(2 * Metrics.rowInset + Metrics.line + hintHeight)),
            role: .staticText,
            label: "\(title), \(hint)")
        setAccessibilityValue(hint)
    }

    override func draw(_ dirtyRect: NSRect) {
        let inner = bounds.insetBy(dx: Metrics.rowInset, dy: 0)
        title.draw(
            in: NSRect(x: inner.minX, y: Metrics.rowInset, width: inner.width, height: Metrics.line),
            font: Fonts.name,
            color: Palette.ink,
            alignment: .center)
        hint.drawWrapped(
            in: NSRect(
                x: inner.minX,
                y: Metrics.rowInset + Metrics.line,
                width: inner.width,
                height: bounds.height - Metrics.rowInset - Metrics.line),
            font: Fonts.sub,
            color: Palette.mute,
            lineHeight: Metrics.subLine)
    }
}

/// The dashed drop target. The view that takes the drop is the whole idle panel, as in the
/// sketch, and it lights this up.
final class DropArea: PanelElement {
    private let hint: String
    /// Says what the panel needs next, in place of the hint.
    private let notice: String?
    var isHot = false {
        didSet { needsDisplay = true }
    }

    init(frame: NSRect, hint: String, notice: String? = nil) {
        self.hint = hint
        self.notice = notice
        super.init(frame: frame, role: .group, label: notice ?? hint)
    }

    override func draw(_ dirtyRect: NSRect) {
        let border = NSBezierPath(
            roundedRect: bounds.insetBy(dx: 0.5, dy: 0.5),
            xRadius: Metrics.rowRadius - 0.5,
            yRadius: Metrics.rowRadius - 0.5)
        border.lineWidth = 1
        if isHot {
            Palette.accentSoft.setFill()
            border.fill()
            Palette.accent.setStroke()
        } else {
            border.setLineDash([3, 3], count: 2, phase: 0)
            Palette.line.setStroke()
        }
        border.stroke()
        (notice ?? hint).draw(
            in: bounds.insetBy(dx: 12, dy: 0),
            font: Fonts.body,
            color: isHot || notice != nil ? Palette.ink : Palette.mute,
            alignment: .center)
    }
}

/// A plain button with an optional icon and a title, centred together.
final class ActionButton: PanelControl {
    private let icon: Icon?
    private let title: String
    private let primary: Bool

    init(frame: NSRect, icon: Icon? = nil, title: String, primary: Bool = false) {
        self.icon = icon
        self.title = title
        self.primary = primary
        super.init(frame: frame, role: .button, label: title)
    }

    private var fill: NSColor {
        guard primary else { return isHovered ? Palette.controlStrong : Palette.control }
        return isHovered
            ? Palette.accent.blended(withFraction: 0.07, of: .white) ?? Palette.accent
            : Palette.accent
    }

    override func draw(_ dirtyRect: NSRect) {
        drawPressable(drawButton)
    }

    private func drawButton() {
        fill.setFill()
        NSBezierPath(
            roundedRect: bounds, xRadius: Metrics.buttonRadius, yRadius: Metrics.buttonRadius
        ).fill()

        let ink = primary ? NSColor.white : Palette.ink
        let titleWidth = title.width(font: Fonts.name)
        let iconWidth = icon == nil ? 0 : Metrics.buttonIcon + Metrics.buttonIconGap
        let left = max(0, (bounds.width - iconWidth - titleWidth) / 2)
        icon?.draw(
            in: NSRect(
                x: left,
                y: (bounds.height - Metrics.buttonIcon) / 2,
                width: Metrics.buttonIcon,
                height: Metrics.buttonIcon),
            color: ink)
        let titleX = left + iconWidth
        title.draw(
            in: NSRect(
                x: titleX,
                y: 0,
                // Exactly the measured width can round below what the text needs, and a title
                // as short as "Aç" then draws as an ellipsis.
                width: min(titleWidth.rounded(.up) + 1, bounds.width - titleX),
                height: bounds.height),
            font: Fonts.name,
            color: ink)
    }
}

final class PanelSwitch: PanelControl {
    private let isOn: Bool

    init(frame: NSRect, isOn: Bool, label: String) {
        self.isOn = isOn
        super.init(frame: frame, role: .checkBox, label: label)
        setAccessibilitySubrole(.switch)
        setAccessibilityValue(isOn ? 1 : 0)
    }

    override func draw(_ dirtyRect: NSRect) {
        (isOn ? Palette.accent : Palette.controlStrong).setFill()
        NSBezierPath(
            roundedRect: bounds,
            xRadius: bounds.height / 2,
            yRadius: bounds.height / 2
        ).fill()

        let knob: CGFloat = 14
        let shadow = NSShadow()
        shadow.shadowOffset = NSSize(width: 0, height: -1)
        shadow.shadowBlurRadius = 2
        shadow.shadowColor = NSColor.black.withAlphaComponent(0.3)
        NSGraphicsContext.saveGraphicsState()
        shadow.set()
        NSColor.white.setFill()
        NSBezierPath(
            ovalIn: NSRect(x: isOn ? 14 : 2, y: 2, width: knob, height: knob)
        ).fill()
        NSGraphicsContext.restoreGraphicsState()
    }
}

/// The footer: the visibility line and its switch.
final class PanelFooter: PanelElement {
    static let height = 1 + 2 * Metrics.footPadding + Metrics.switchSize.height

    private let label: String

    init(frame: NSRect, label: String, isOn: Bool, onToggle: (() -> Void)? = nil) {
        self.label = label
        super.init(frame: frame, role: .group, label: label)
        let toggle = PanelSwitch(
            frame: NSRect(
                x: frame.width - Metrics.padding - Metrics.switchSize.width,
                y: 1 + Metrics.footPadding,
                width: Metrics.switchSize.width,
                height: Metrics.switchSize.height),
            isOn: isOn,
            label: label)
        toggle.onPress = onToggle
        addSubview(toggle)
    }

    override func draw(_ dirtyRect: NSRect) {
        Palette.line.setFill()
        NSRect(x: 0, y: 0, width: bounds.width, height: 1).fill(using: .sourceOver)
        label.draw(
            in: NSRect(
                x: Metrics.padding,
                y: 1,
                width: bounds.width - 2 * Metrics.padding - Metrics.switchSize.width - 6,
                height: bounds.height - 1),
            font: Fonts.sub,
            color: Palette.mute)
    }
}
