import AppKit

extension IncomingModel {
    /// `failed.insufficient_storage` and the sketch's size, in a render.
    static let sampleSize: UInt64 = 24_600_000

    /// The sketch's three photos. The render holds a made-up gradient, not a photo.
    static let sample = IncomingModel(
        id: 1,
        sender: PeerText("MASAÜSTÜ-PC"),
        summary: ItemKind.summary([.photo, .photo, .photo]),
        totalSize: sampleSize,
        preview: sampleImage,
        tiles: 3)

    /// Under 257 bytes, so the Ask holds only its kind and size.
    static let sampleShortText = IncomingModel(
        id: 2,
        sender: PeerText("MASAÜSTÜ-PC"),
        summary: ItemKind.summary([.text]),
        totalSize: 42,
        icon: .text,
        unseenText: true)

    static let sampleText = IncomingModel(
        id: 3,
        sender: PeerText("MASAÜSTÜ-PC"),
        summary: ItemKind.summary([.text]),
        totalSize: 1_840,
        icon: .text,
        line: PeerText(
            String(
                repeating: "The start of a long note, as far as 256 bytes of it goes, on three lines. ",
                count: 4)))

    static let sampleLink = IncomingModel(
        id: 4,
        sender: PeerText("MASAÜSTÜ-PC"),
        summary: ItemKind.summary([.link]),
        totalSize: 0,
        icon: .link,
        line: PeerText("https://example.com/a/rather/long/path/to/something?with=a&query=string"))

    static let sampleUnpaired = IncomingModel(
        id: 5,
        sender: PeerText("MASAÜSTÜ-PC"),
        summary: ItemKind.summary([.file]),
        totalSize: 1_200_000,
        paired: false,
        line: PeerText("Report for October.pdf"))

    private static var sampleImage: CGImage? {
        let side = 96
        let colors = [
            CGColor(srgbRed: 0x9d / 255, green: 0xb0 / 255, blue: 0xa0 / 255, alpha: 1),
            CGColor(srgbRed: 0x5d / 255, green: 0x75 / 255, blue: 0x62 / 255, alpha: 1),
        ]
        guard
            let space = CGColorSpace(name: CGColorSpace.sRGB),
            let gradient = CGGradient(
                colorsSpace: space, colors: colors as CFArray, locations: [0.1, 1]),
            let context = CGContext(
                data: nil,
                width: side,
                height: side,
                bitsPerComponent: 8,
                bytesPerRow: 0,
                space: space,
                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
        else { return nil }
        context.drawLinearGradient(
            gradient,
            start: CGPoint(x: 20, y: CGFloat(side)),
            end: CGPoint(x: 76, y: 0),
            options: [.drawsBeforeStartLocation, .drawsAfterEndLocation])
        return context.makeImage()
    }

    /// The app's own warning, in the app's own voice, for the panel and the notification.
    var warning: String? {
        guard unseenText else { return nil }
        return (onlyText ? UIString.incomingTextUnseen : .incomingSomeTextUnseen).text
    }

    /// The line under the summary. Nil when there is nothing to say: a link has no size.
    func sizeLine(locale: Locale = .autoupdatingCurrent) -> String? {
        let size = totalSize == 0 ? nil : LocaleFormat.size(Int64(clamping: totalSize), locale: locale)
        switch (size, paired) {
        case (let size?, true): return size
        case (let size?, false): return UIString.incomingSizeNotPaired(size: size)
        case (nil, true): return nil
        case (nil, false): return UIString.incomingNotPaired.text
        }
    }
}

/// A peer's text sits in a well, so it cannot pass for the app's own words.
enum PeerWell {
    private static let inset = NSSize(width: 8, height: 6)
    private static let radius: CGFloat = 8
    private static let lines = 3
    private static let width = Metrics.panelWidth - 2 * Metrics.padding

    /// Takes up to three lines, each starting at the panel's padding.
    static func frame(for line: PeerText, y: CGFloat) -> NSRect {
        let height = line.text.linesHeight(
            width: width - 2 * inset.width,
            font: Fonts.sub,
            lineHeight: Metrics.subLine,
            lines: lines)
        return NSRect(x: Metrics.padding, y: y, width: width, height: ceil(height + 2 * inset.height))
    }

    static func draw(_ line: PeerText, in well: NSRect) {
        Palette.control.setFill()
        NSBezierPath(roundedRect: well, xRadius: radius, yRadius: radius).fill()
        line.text.drawLines(
            in: well.insetBy(dx: inset.width, dy: inset.height),
            font: Fonts.sub,
            color: Palette.ink,
            lineHeight: Metrics.subLine)
    }
}

/// The Incoming state of docs/ui-sketch.html. The sketch's stack is a stand-in for photos, and an
/// Ask holds one image, so every tile shows it, or a neutral tile with the kind's icon.
final class IncomingView: PanelSurface {
    private static let stack: CGFloat = 58
    private static let tile: CGFloat = 48
    private static let tileRadius: CGFloat = 7
    private static let tileIcon: CGFloat = 24
    private static let leadingGap: CGFloat = 12
    private static let textWidth =
        Metrics.panelWidth - 2 * Metrics.padding - stack - leadingGap
    private static let wellWidth = Metrics.panelWidth - 2 * Metrics.padding

    let model: IncomingModel
    private let sizeLine: String?
    private var well = NSRect.zero
    private var warningBox = NSRect.zero

    /// With no `actions`, as in a render, it only draws.
    init(model: IncomingModel, solid: Bool = false, actions: PanelActions? = nil) {
        self.model = model
        sizeLine = model.sizeLine()
        super.init(solid: solid)
        let wants = UIString.incomingWantsToSend(summary: model.summary)
        setAccessibilityElement(true)
        setAccessibilityRole(.group)
        setAccessibilityLabel(
            [model.sender.text, wants, sizeLine, model.line?.text, model.warning]
                .compactMap { $0 }
                .joined(separator: ", "))

        var y = Metrics.padding + Self.stack
        if let line = model.line {
            y += Metrics.blockGap
            well = PeerWell.frame(for: line, y: y)
            y += well.height
        }
        if let warning = model.warning {
            let height = warning.wrappedHeight(
                width: Self.wellWidth, font: Fonts.sub, lineHeight: Metrics.subLine)
            y += Metrics.blockGap
            warningBox = NSRect(x: Metrics.padding, y: y, width: Self.wellWidth, height: height)
            y += height
        }
        y += Metrics.blockGap

        let width = ((Self.wellWidth - Metrics.buttonGap) / 2).rounded(.down)
        let decline = ActionButton(
            frame: NSRect(x: Metrics.padding, y: y, width: width, height: Metrics.buttonHeight),
            title: UIString.incomingDecline.text)
        let accept = ActionButton(
            frame: NSRect(
                x: Metrics.padding + width + Metrics.buttonGap,
                y: y,
                width: width,
                height: Metrics.buttonHeight),
            title: UIString.incomingAccept.text,
            primary: true)
        if let actions {
            let id = model.id
            decline.onPress = { actions.decline(id) }
            accept.onPress = { actions.accept(id) }
        }
        addSubview(decline)
        addSubview(accept)
        y += Metrics.buttonHeight + Metrics.padding
        setFrameSize(NSSize(width: Metrics.panelWidth, height: y))
    }

    override func drawContent() {
        drawStack()

        let x = Metrics.padding + Self.stack + Self.leadingGap
        let lines = Metrics.line * 2 + (sizeLine == nil ? 0 : Metrics.subLine)
        var y = Metrics.padding + (Self.stack - lines) / 2
        model.sender.text.draw(
            in: NSRect(x: x, y: y, width: Self.textWidth, height: Metrics.line),
            font: Fonts.name,
            color: Palette.ink)
        y += Metrics.line
        UIString.incomingWantsToSend(summary: model.summary).draw(
            in: NSRect(x: x, y: y, width: Self.textWidth, height: Metrics.line),
            font: Fonts.body,
            color: Palette.ink)
        y += Metrics.line
        sizeLine?.draw(
            in: NSRect(x: x, y: y, width: Self.textWidth, height: Metrics.subLine),
            font: Fonts.sub,
            color: Palette.mute)

        if let line = model.line {
            PeerWell.draw(line, in: well)
        }
        model.warning?.drawWrapped(
            in: warningBox,
            font: Fonts.sub,
            color: Palette.mute,
            lineHeight: Metrics.subLine,
            alignment: .left)
    }

    /// Back to front, each 5 points along the sketch's diagonal, centred when there are fewer.
    private func drawStack() {
        let step: CGFloat = 5
        let count = CGFloat(model.tiles)
        let margin = (Self.stack - Self.tile - (count - 1) * step) / 2
        for index in 0..<model.tiles {
            let along = CGFloat(index)
            drawTile(
                in: NSRect(
                    x: Metrics.padding + margin + (count - 1 - along) * step,
                    y: Metrics.padding + margin + along * step,
                    width: Self.tile,
                    height: Self.tile),
                front: index == model.tiles - 1)
        }
    }

    private func drawTile(in rect: NSRect, front: Bool) {
        let shape = NSBezierPath(
            roundedRect: rect, xRadius: Self.tileRadius, yRadius: Self.tileRadius)
        let shadow = NSShadow()
        shadow.shadowOffset = NSSize(width: 0, height: -2)
        shadow.shadowBlurRadius = 6
        shadow.shadowColor = NSColor.black.withAlphaComponent(0.2)
        NSGraphicsContext.saveGraphicsState()
        shadow.set()
        Palette.panelEdge.setFill()
        NSBezierPath(
            roundedRect: rect.insetBy(dx: -1, dy: -1),
            xRadius: Self.tileRadius + 1,
            yRadius: Self.tileRadius + 1
        ).fill()
        NSGraphicsContext.restoreGraphicsState()

        if let preview = model.preview {
            NSGraphicsContext.saveGraphicsState()
            shape.addClip()
            let (width, height) = (CGFloat(preview.width), CGFloat(preview.height))
            let side = min(width, height)
            NSImage(cgImage: preview, size: NSSize(width: width, height: height)).draw(
                in: rect,
                from: NSRect(x: (width - side) / 2, y: (height - side) / 2, width: side, height: side),
                operation: .sourceOver,
                fraction: 1,
                respectFlipped: true,
                hints: nil)
            NSGraphicsContext.restoreGraphicsState()
            return
        }
        Palette.panelSolid.setFill()
        shape.fill()
        Palette.control.setFill()
        shape.fill()
        if front {
            let inset = (Self.tile - Self.tileIcon) / 2
            model.icon.draw(in: rect.insetBy(dx: inset, dy: inset), color: Palette.mute)
        }
    }
}
