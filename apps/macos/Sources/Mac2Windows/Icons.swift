import AppKit

/// The line icons of docs/ui-sketch.html, on its 20-point grid with y pointing down.
enum Icon {
    case arrows
    case desktop
    case laptop
    case plus
    case gear
    case file
    case folder
    case text
    case link
    case clip
    case check
    case warn
    case back
    case close
    /// Rename, in a paired device's row. `glyph.rs` holds the same points.
    case pencil
    /// The head's light and dark switch: the sketch's first gear, which read as brightness.
    case sun

    private var lineWidth: CGFloat {
        switch self {
        case .arrows, .plus: return 1.6
        case .check: return 2
        case .warn: return 1.8
        default: return 1.5
        }
    }

    private var path: NSBezierPath {
        let path = NSBezierPath()
        switch self {
        case .arrows:
            path.polyline((3, 7), (15, 7))
            path.polyline((12, 4), (15, 7), (12, 10))
            path.polyline((17, 13), (5, 13))
            path.polyline((8, 10), (5, 13), (8, 16))
        case .desktop:
            path.appendRoundedRect(
                NSRect(x: 2.5, y: 3.5, width: 15, height: 10), xRadius: 1.5, yRadius: 1.5)
            path.polyline((7.5, 16.5), (12.5, 16.5))
            path.polyline((10, 13.5), (10, 16.5))
        case .laptop:
            path.appendRoundedRect(
                NSRect(x: 4, y: 4.5, width: 12, height: 8.5), xRadius: 1.5, yRadius: 1.5)
            path.polyline((2, 15.5), (18, 15.5))
        case .plus:
            path.polyline((10, 4.5), (10, 15.5))
            path.polyline((4.5, 10), (15.5, 10))
        case .gear:
            // A cog with eight teeth, which the sketch's spoked gear did not read as: people
            // took it for a brightness control. `glyph.rs` holds the same points.
            path.appendOval(in: NSRect(x: 7.5, y: 7.5, width: 5, height: 5))
            path.polyline(
                (8.62, 4.47), (8.81, 2.49), (11.19, 2.49), (11.38, 4.47), (12.94, 5.11),
                (14.47, 3.85), (16.15, 5.53), (14.89, 7.06), (15.53, 8.62), (17.51, 8.81),
                (17.51, 11.19), (15.53, 11.38), (14.89, 12.94), (16.15, 14.47), (14.47, 16.15),
                (12.94, 14.89), (11.38, 15.53), (11.19, 17.51), (8.81, 17.51), (8.62, 15.53),
                (7.06, 14.89), (5.53, 16.15), (3.85, 14.47), (5.11, 12.94), (4.47, 11.38),
                (2.49, 11.19), (2.49, 8.81), (4.47, 8.62), (5.11, 7.06), (3.85, 5.53),
                (5.53, 3.85), (7.06, 5.11))
            path.close()
        case .file:
            path.polyline((5.5, 2.5), (11.5, 2.5), (14.5, 5.5), (14.5, 17.5), (5.5, 17.5))
            path.close()
            path.polyline((11.5, 2.5), (11.5, 5.5), (14.5, 5.5))
        case .folder:
            path.polyline((2.5, 5), (8, 5), (10, 7.5), (17.5, 7.5), (17.5, 15.5), (2.5, 15.5))
            path.close()
        case .text:
            path.polyline((4, 5.5), (16, 5.5))
            path.polyline((4, 10), (16, 10))
            path.polyline((4, 14.5), (11, 14.5))
        case .link:
            path.appendRoundedRect(
                NSRect(x: 2.5, y: 7, width: 8.5, height: 6), xRadius: 3, yRadius: 3)
            path.appendRoundedRect(
                NSRect(x: 9, y: 7, width: 8.5, height: 6), xRadius: 3, yRadius: 3)
        case .clip:
            path.appendRoundedRect(
                NSRect(x: 4.5, y: 4, width: 11, height: 13.5), xRadius: 1.5, yRadius: 1.5)
            path.polyline((7.5, 4), (7.5, 2.5), (12.5, 2.5), (12.5, 4))
        case .check:
            path.polyline((4.5, 10.5), (8, 14), (15.5, 6))
        case .warn:
            path.polyline((10, 5), (10, 11))
            path.polyline((10, 14.5), (10, 14.51))
        case .back:
            path.polyline((12.5, 4.5), (7, 10), (12.5, 15.5))
        case .close:
            path.polyline((5.5, 5.5), (14.5, 14.5))
            path.polyline((14.5, 5.5), (5.5, 14.5))
        case .pencil:
            path.polyline((4, 16), (4.6, 12.9), (12.6, 4.9), (15.1, 7.4), (7.1, 15.4))
            path.close()
            path.polyline((10.9, 6.6), (13.4, 9.1))
        case .sun:
            path.appendOval(in: NSRect(x: 7.5, y: 7.5, width: 5, height: 5))
            path.polyline((10, 2.5), (10, 4.5))
            path.polyline((10, 15.5), (10, 17.5))
            path.polyline((2.5, 10), (4.5, 10))
            path.polyline((15.5, 10), (17.5, 10))
            path.polyline((4.7, 4.7), (6.1, 6.1))
            path.polyline((13.9, 13.9), (15.3, 15.3))
            path.polyline((4.7, 15.3), (6.1, 13.9))
            path.polyline((13.9, 6.1), (15.3, 4.7))
        }
        return path
    }

    /// Strokes the icon into `rect` of a view whose y points down.
    func draw(in rect: NSRect, color: NSColor) {
        let scale = rect.width / 20
        var transform = AffineTransform(translationByX: rect.minX, byY: rect.minY)
        transform.scale(scale)
        let path = path
        path.transform(using: transform)
        path.lineWidth = lineWidth * scale
        path.lineCapStyle = .round
        path.lineJoinStyle = .round
        color.setStroke()
        path.stroke()
    }

    /// A template image, so the menu bar picks the colour.
    func templateImage(size: CGFloat) -> NSImage {
        let image = NSImage(size: NSSize(width: size, height: size), flipped: true) { rect in
            self.draw(in: rect, color: .black)
            return true
        }
        image.isTemplate = true
        return image
    }

    /// The status item while a PC controls this Mac: the icon cut out of a filled rounded square.
    /// A template too, so it shows on any menu bar, where a tint left it black on a dark one.
    func activeTemplateImage(size: CGFloat) -> NSImage {
        let image = NSImage(size: NSSize(width: size, height: size), flipped: true) { rect in
            NSColor.black.setFill()
            NSBezierPath(roundedRect: rect, xRadius: size * 0.22, yRadius: size * 0.22).fill()
            NSGraphicsContext.current?.compositingOperation = .destinationOut
            self.draw(in: rect.insetBy(dx: size * 0.15, dy: size * 0.15), color: .black)
            return true
        }
        image.isTemplate = true
        return image
    }

    /// The status item during a transfer: the sketch's ring around its icon at 0.72, with
    /// `fraction` of the ring filled clockwise from the top.
    ///
    /// The sketch paints the ring in the accent colour. This stays a template, so it follows
    /// the menu bar over any wallpaper, and the alpha of the track stands in for `--line`.
    static func ringImage(fraction: Double, size: CGFloat = 20) -> NSImage {
        let fraction = min(max(fraction, 0), 1)
        let image = NSImage(size: NSSize(width: size, height: size), flipped: true) { rect in
            let middle = NSPoint(x: rect.midX, y: rect.midY)
            let radius = size / 2 - 1
            NSColor.black.withAlphaComponent(0.25).setStroke()
            let track = NSBezierPath(ovalIn: rect.insetBy(dx: 1, dy: 1))
            track.lineWidth = 2
            track.stroke()
            if fraction > 0 {
                let arc = NSBezierPath()
                // `flipped` turns the view's y over, so a clockwise look is `clockwise: false`.
                arc.appendArc(
                    withCenter: middle,
                    radius: radius,
                    startAngle: -90,
                    endAngle: -90 + 360 * fraction,
                    clockwise: false)
                arc.lineWidth = 2
                NSColor.black.setStroke()
                arc.stroke()
            }
            let icon = size * 0.72 * 17 / 20
            Icon.arrows.draw(
                in: NSRect(
                    x: middle.x - icon / 2, y: middle.y - icon / 2, width: icon, height: icon),
                color: .black)
            return true
        }
        image.isTemplate = true
        return image
    }
}

extension NSBezierPath {
    fileprivate func polyline(_ first: (CGFloat, CGFloat), _ rest: (CGFloat, CGFloat)...) {
        move(to: NSPoint(x: first.0, y: first.1))
        for point in rest {
            line(to: NSPoint(x: point.0, y: point.1))
        }
    }
}
