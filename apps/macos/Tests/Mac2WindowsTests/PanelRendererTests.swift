import AppKit
import Testing

@testable import Mac2Windows

/// Bytes of an image, read top down.
struct Pixels {
    struct Pixel: Equatable {
        let red, green, blue, alpha: UInt8
    }

    let width: Int
    let height: Int
    private let bytesPerRow: Int
    private let data: [UInt8]

    init(_ image: CGImage) {
        let rep = NSBitmapImageRep(cgImage: image)
        width = rep.pixelsWide
        height = rep.pixelsHigh
        bytesPerRow = rep.bytesPerRow
        data = Array(UnsafeBufferPointer(start: rep.bitmapData, count: rep.bytesPerRow * height))
    }

    subscript(x: Int, y: Int) -> Pixel {
        let at = y * bytesPerRow + x * 4
        return Pixel(red: data[at], green: data[at + 1], blue: data[at + 2], alpha: data[at + 3])
    }
}

@Suite struct PanelRendererTests {
    @Test func `the idle view has the sketch's height`() {
        let view = IdleView(model: .sample)
        #expect(view.frame.size == NSSize(width: 340, height: 312))
    }

    @Test func `each device adds one row`() {
        func model(_ count: Int) -> IdleModel {
            IdleModel(
                devices: (0..<count).map {
                    Device(id: "\($0)", name: "PC", kind: .desktop, status: .paired)
                },
                visibleToEveryone: false)
        }
        #expect(IdleView(model: model(2)).frame.height - IdleView(model: model(1)).frame.height == 56)
    }

    @Test func `a long list scrolls instead of leaving the screen`() {
        let five = IdleModel(
            devices: Array(IdleModel.crowded.devices.prefix(5)), visibleToEveryone: false)
        let view = IdleView(model: five)
        #expect(IdleView(model: .crowded).frame.height == view.frame.height)
        #expect(!view.subviews.contains { $0 is NSScrollView })

        let scroll = IdleView(model: .crowded).subviews.compactMap { $0 as? NSScrollView }.first
        let list = try? #require(scroll?.documentView)
        #expect(list?.frame.height == CGFloat(7 * 56 - 2))
    }

    @Test func `the empty state says so in place of the rows`() {
        let view = IdleView(model: .empty)
        let notices = view.subviews.compactMap { $0 as? EmptyNotice }
        #expect(notices.count == 1)
        #expect(view.subviews.filter { $0 is DeviceRow }.count == 1)
        #expect(view.subviews.contains { $0 is DropArea })
        #expect(view.subviews.contains { $0 is PanelFooter })
    }

    @Test func `the empty hint has room in both languages`() {
        for hint in ["Open Osprey on the other device, on the same network.",
            "Diğer cihazda, aynı ağda Osprey’i aç."] {
            let notice = EmptyNotice(y: 0, width: 312, title: "t", hint: hint)
            #expect(notice.frame.height >= 8 + 18.85 + 17)
            let lines = hint.wrappedHeight(width: 296, font: Fonts.sub, lineHeight: Metrics.subLine)
            #expect(notice.frame.height >= 16 + 18.85 + lines)
        }
    }

    @Test func `everything sits on whole points`() {
        for model in [IdleModel.sample, .empty, .crowded] {
            let view = IdleView(model: model)
            for child in view.subviews {
                #expect(child.frame.minY == child.frame.minY.rounded(), "\(child)")
                #expect(child.frame.height == child.frame.height.rounded(), "\(child)")
            }
        }
    }

    @Test(arguments: RenderState.allCases, [RenderAppearance.light, .dark])
    func `every state renders in both appearances`(
        state: RenderState, appearance: RenderAppearance
    ) throws {
        let data = try PanelRenderer.png(
            RenderRequest(state: state, appearance: appearance, out: ""))
        #expect(NSBitmapImageRep(data: data) != nil)
    }

    @Test func `the solid state covers the material`() throws {
        let plain = try #require(PanelRenderer.bitmap(of: IdleView(model: .sample)))
        let solid = try #require(PanelRenderer.bitmap(of: IdleView(model: .sample, solid: true)))
        let (a, b) = (Pixels(plain), Pixels(solid))
        // The middle of the panel, away from any control.
        #expect(a[6, 300] != b[6, 300])
        #expect(b[6, 300].alpha == 255)
    }

    @Test func `a name with stacked marks stays in its line`() throws {
        let stack = String(repeating: "\u{0301}\u{0323}", count: 24)
        func row(_ name: String) throws -> Pixels {
            let view = DeviceRow(
                frame: NSRect(x: 0, y: 0, width: 312, height: 54),
                icon: .desktop, name: name, detail: "Paired", mark: .ready)
            return Pixels(try #require(PanelRenderer.bitmap(of: view)))
        }
        let plain = try row("Zalgo")
        let tall = try row("Z\(stack)algo\(stack)")
        // The name's line is about y 8 to 27, the only part that may differ.
        var moved = 0
        for y in 0..<plain.height where y < 14 || y > 56 {
            for x in 0..<plain.width where plain[x, y] != tall[x, y] {
                moved += 1
            }
        }
        #expect(moved == 0)
    }

    @Test func `light and dark differ and are twice the size`() throws {
        let light = try PanelRenderer.png(
            RenderRequest(state: .idle, appearance: .light, out: ""))
        let dark = try PanelRenderer.png(
            RenderRequest(state: .idle, appearance: .dark, out: ""))
        #expect(light != dark)
        let image = try #require(NSBitmapImageRep(data: light))
        #expect(image.pixelsWide == 680)
        #expect(image.pixelsHigh == 624)
    }
}
