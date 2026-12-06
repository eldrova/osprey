import AppKit
import Testing

@testable import Mac2Windows

@Suite struct PanelPlacementTests {
    let size = NSSize(width: 340, height: 300)
    let visible = NSRect(x: 0, y: 0, width: 1512, height: 919)

    @Test func `the panel hangs below the icon with it near the right edge`() {
        let icon = NSRect(x: 1000, y: 919, width: 30, height: 24)
        let frame = PanelPlacement.frame(size: size, icon: icon, visible: visible)
        #expect(frame.maxY == 913)
        #expect(frame.maxX == icon.midX + 26)
        #expect(frame.size == size)
    }

    @Test func `an icon at the far right keeps the screen margin`() {
        let icon = NSRect(x: 1490, y: 919, width: 22, height: 24)
        let frame = PanelPlacement.frame(size: size, icon: icon, visible: visible)
        #expect(frame.maxX == 1500)
    }

    @Test func `an icon at the far left keeps the screen margin`() {
        let icon = NSRect(x: 4, y: 919, width: 22, height: 24)
        let frame = PanelPlacement.frame(size: size, icon: icon, visible: visible)
        #expect(frame.minX == 12)
    }

    @Test func `a second screen to the left uses its own edges`() {
        let screen = NSRect(x: -1920, y: 0, width: 1920, height: 1055)
        let icon = NSRect(x: -30, y: 1055, width: 22, height: 24)
        let frame = PanelPlacement.frame(size: size, icon: icon, visible: screen)
        #expect(frame.maxX == -12)
        #expect(frame.maxY == 1049)
    }
}
