import AppKit

/// The tokens of docs/ui-sketch.html for macOS. Each resolves against the appearance in force
/// at drawing time, so a view never needs to know which one it is in.
enum Palette {
    static let ink = color(light: (0x1c, 0x1c, 0x1e, 1), dark: (0xf3, 0xf3, 0xf4, 1))
    static let mute = color(light: (0x6c, 0x6c, 0x72, 1), dark: (0xa2, 0xa2, 0xa9, 1))
    static let line = color(light: (0, 0, 0, 0.08), dark: (255, 255, 255, 0.1))
    static let control = color(light: (0, 0, 0, 0.055), dark: (255, 255, 255, 0.09))
    static let controlStrong = color(light: (0, 0, 0, 0.09), dark: (255, 255, 255, 0.14))
    static let accent = color(light: (0x0a, 0x7c, 0xff, 1), dark: (0x2b, 0x8f, 0xff, 1))
    static let ok = color(light: (0x0f, 0x7b, 0x3f, 1), dark: (0x6f, 0xd4, 0x9a, 1))
    static let danger = color(light: (0xc4, 0x2b, 0x1c, 1), dark: (0xff, 0x8f, 0x80, 1))
    static let hover = color(light: (0, 0, 0, 0.05), dark: (255, 255, 255, 0.07))
    /// `color-mix` with transparent in the sketch, which is the colour at that alpha.
    static let accentSoft = color(light: (0x0a, 0x7c, 0xff, 0.12), dark: (0x2b, 0x8f, 0xff, 0.12))
    static let okSoft = color(light: (0x0f, 0x7b, 0x3f, 0.15), dark: (0x6f, 0xd4, 0x9a, 0.15))
    static let dangerSoft = color(light: (0xc4, 0x2b, 0x1c, 0.14), dark: (0xff, 0x8f, 0x80, 0.14))
    static let panelEdge = color(light: (255, 255, 255, 0.65), dark: (255, 255, 255, 0.1))

    /// The panel under Reduce Transparency: the sketch's panel colour over its page, opaque.
    static let panelSolid = color(light: (248, 248, 249, 1), dark: (35, 35, 37, 1))

    /// Stand-ins for the real material, used only by the PNG renderer.
    static let renderPanel = color(light: (250, 250, 251, 0.74), dark: (40, 40, 43, 0.72))
    static let renderWall = color(light: (0xd7, 0xdb, 0xdc, 1), dark: (0x1b, 0x1e, 0x21, 1))

    private typealias Components = (red: Double, green: Double, blue: Double, alpha: Double)

    private static func color(light: Components, dark: Components) -> NSColor {
        NSColor(name: nil) { appearance in
            let isDark = appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
            let value = isDark ? dark : light
            return NSColor(
                srgbRed: value.red / 255,
                green: value.green / 255,
                blue: value.blue / 255,
                alpha: value.alpha
            )
        }
    }
}
