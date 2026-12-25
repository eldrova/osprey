import AppKit
import COsprey
import Carbon.HIToolbox

/// Posts the input of a control session as this Mac's own (docs/protocol.md section 5.11).
///
/// The core calls `handle` on a session's thread, so this touches nothing of AppKit but the
/// event calls, which any thread may use, and a lock keeps two sessions from tearing one state.
/// `prepare` runs on main and takes what only main may read. Without Accessibility the system
/// drops every posted event silently, which is why `RemoteControl` tells the core first.
nonisolated final class InputInjector: @unchecked Sendable {
    /// HID usages arrive as Windows' keys, and `osprey_mac_key_code` makes Ctrl Command, the Windows
    /// key Control and Alt Option, so Ctrl+C copies here as it does on the PC.
    private struct Modifier {
        let flag: CGEventFlags
        /// The `NX_DEVICE*KEYMASK` bit, which apps read to tell left from right.
        let side: UInt64
    }

    private static let modifiers: [UInt16: Modifier] = [
        UInt16(kVK_Command): Modifier(flag: .maskCommand, side: 0x08),
        UInt16(kVK_RightCommand): Modifier(flag: .maskCommand, side: 0x10),
        UInt16(kVK_Shift): Modifier(flag: .maskShift, side: 0x02),
        UInt16(kVK_RightShift): Modifier(flag: .maskShift, side: 0x04),
        UInt16(kVK_Option): Modifier(flag: .maskAlternate, side: 0x20),
        UInt16(kVK_RightOption): Modifier(flag: .maskAlternate, side: 0x40),
        UInt16(kVK_Control): Modifier(flag: .maskControl, side: 0x01),
        UInt16(kVK_RightControl): Modifier(flag: .maskControl, side: 0x2000),
    ]
    /// Keys a Mac keyboard sends with the function flag, and the arrows with the keypad flag too,
    /// as a real keyboard does: some apps read them.
    private static let arrows: Set<Int> = [kVK_LeftArrow, kVK_RightArrow, kVK_UpArrow, kVK_DownArrow]
    private static let functionKeys: Set<Int> = [
        kVK_F1, kVK_F2, kVK_F3, kVK_F4, kVK_F5, kVK_F6, kVK_F7, kVK_F8, kVK_F9, kVK_F10,
        kVK_F11, kVK_F12, kVK_F13, kVK_F14, kVK_F15, kVK_F16, kVK_F17, kVK_F18, kVK_F19, kVK_F20,
        kVK_Home, kVK_End, kVK_PageUp, kVK_PageDown, kVK_ForwardDelete, kVK_Help,
    ]
    /// Windows counts 120 to a wheel notch and scrolls three lines for one.
    private static let wheelUnitsPerLine: Int32 = 40
    /// Two clicks this close, in points, can make a double click.
    private static let clickSlop: CGFloat = 4

    private let lock = NSLock()
    private let source: CGEventSource? = {
        let source = CGEventSource(stateID: .combinedSessionState)
        // The system otherwise holds this Mac's own mouse still for a quarter second after each
        // posted event, so the person at the Mac could not take it back.
        source?.localEventsSuppressionInterval = 0
        return source
    }()

    private var iso = false
    private var doubleClickInterval: TimeInterval = 0.5
    /// Mac key codes of the modifiers held down.
    private var modifiersDown: Set<UInt16> = []
    private var capsLock = false
    /// HID usages of the other keys held down, to tell a repeat.
    private var keysDown: Set<UInt16> = []
    private var buttonsDown: Set<UInt8> = []
    /// Where the last move put the pointer, and when. The system's own position lags a posted
    /// move, so a burst of moves builds on this one.
    private var pointer: (at: CGPoint, time: TimeInterval)?
    private var lastClick: (button: UInt8, time: TimeInterval, at: CGPoint, count: Int64)?
    private var wheelRest = (x: Int32(0), y: Int32(0))

    /// Reads what only main may: the keyboard type and the double-click interval. Call it before
    /// a session's input comes.
    @MainActor func prepare() {
        let iso = KBGetLayoutType(Int16(LMGetKbdType())) == kKeyboardISO
        let interval = NSEvent.doubleClickInterval
        lock.withLock {
            self.iso = iso
            doubleClickInterval = interval
        }
    }

    /// Forgets what a session held, once nothing runs. The core let go of every key and button
    /// before it reports an end, so this only clears what a lost event could have left.
    func reset() {
        lock.withLock {
            modifiersDown = []
            keysDown = []
            buttonsDown = []
            pointer = nil
            lastClick = nil
            wheelRest = (0, 0)
        }
    }

    func handle(_ input: OspreyInput) {
        lock.withLock {
            switch Int32(input.kind) {
            case OSPREY_INPUT_MOVE: move(dx: input.dx, dy: input.dy)
            case OSPREY_INPUT_BUTTON: button(input.button, down: input.down)
            case OSPREY_INPUT_WHEEL: wheel(dx: input.dx, dy: input.dy)
            case OSPREY_INPUT_KEY: key(input.usage, down: input.down)
            default: break
            }
        }
    }

    // MARK: Keys

    private var flags: CGEventFlags {
        var flags = CGEventFlags()
        var sides: UInt64 = 0
        for code in modifiersDown {
            guard let modifier = Self.modifiers[code] else { continue }
            flags.insert(modifier.flag)
            sides |= modifier.side
        }
        if capsLock {
            flags.insert(.maskAlphaShift)
        }
        return CGEventFlags(rawValue: flags.rawValue | sides)
    }

    private func key(_ usage: UInt16, down: Bool) {
        var code: UInt16 = 0
        guard osprey_mac_key_code(usage, iso, &code) == OSPREY_OK else { return }
        if Self.modifiers[code] != nil {
            if down {
                modifiersDown.insert(code)
            } else {
                modifiersDown.remove(code)
            }
            postFlagsChanged(code)
            return
        }
        if Int(code) == kVK_CapsLock {
            // A toggle: it changes on the press and repeats nothing.
            if down && !keysDown.contains(usage) {
                capsLock.toggle()
                postFlagsChanged(code)
            }
            if down {
                keysDown.insert(usage)
            } else {
                keysDown.remove(usage)
            }
            return
        }
        let repeated = down && keysDown.contains(usage)
        if down {
            keysDown.insert(usage)
        } else {
            keysDown.remove(usage)
        }
        guard let event = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: down) else {
            return
        }
        var extra = CGEventFlags()
        if Self.functionKeys.contains(Int(code)) || Self.arrows.contains(Int(code)) {
            extra.insert(.maskSecondaryFn)
        }
        if Self.arrows.contains(Int(code)) {
            extra.insert(.maskNumericPad)
        }
        event.flags = CGEventFlags(rawValue: flags.rawValue | extra.rawValue)
        if repeated {
            event.setIntegerValueField(.keyboardEventAutorepeat, value: 1)
        }
        event.post(tap: .cghidEventTap)
    }

    private func postFlagsChanged(_ code: UInt16) {
        guard let event = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: true) else {
            return
        }
        event.type = .flagsChanged
        event.flags = flags
        event.post(tap: .cghidEventTap)
    }

    // MARK: Pointer

    private func position(now: TimeInterval) -> CGPoint {
        if let pointer, now - pointer.time < 0.1 {
            return pointer.at
        }
        return CGEvent(source: nil)?.location ?? .zero
    }

    /// The point, kept on a display: past the edge of all of them it stops at the edge of the one
    /// it came from.
    private static func onScreen(_ point: CGPoint, from previous: CGPoint) -> CGPoint {
        var count: UInt32 = 0
        var displays = [CGDirectDisplayID](repeating: 0, count: 16)
        guard CGGetActiveDisplayList(UInt32(displays.count), &displays, &count) == .success else {
            return point
        }
        let bounds = displays.prefix(Int(count)).map { CGDisplayBounds($0) }
        if bounds.contains(where: { $0.contains(point) }) {
            return point
        }
        let home = bounds.first { $0.contains(previous) } ?? bounds.first ?? .zero
        return CGPoint(
            x: min(max(point.x, home.minX), home.maxX - 1),
            y: min(max(point.y, home.minY), home.maxY - 1))
    }

    private func move(dx: Int32, dy: Int32) {
        let now = ProcessInfo.processInfo.systemUptime
        let from = position(now: now)
        let to = Self.onScreen(CGPoint(x: from.x + CGFloat(dx), y: from.y + CGFloat(dy)), from: from)
        pointer = (to, now)
        let type: CGEventType
        let button: CGMouseButton
        if buttonsDown.contains(0) {
            (type, button) = (.leftMouseDragged, .left)
        } else if buttonsDown.contains(1) {
            (type, button) = (.rightMouseDragged, .right)
        } else if let other = buttonsDown.min() {
            (type, button) = (.otherMouseDragged, CGMouseButton(rawValue: UInt32(other)) ?? .center)
        } else {
            (type, button) = (.mouseMoved, .left)
        }
        guard let event = CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: to, mouseButton: button)
        else { return }
        event.setIntegerValueField(.mouseEventDeltaX, value: Int64(dx))
        event.setIntegerValueField(.mouseEventDeltaY, value: Int64(dy))
        event.flags = flags
        event.post(tap: .cghidEventTap)
    }

    private func button(_ number: UInt8, down: Bool) {
        guard number <= 4 else { return }
        if down {
            buttonsDown.insert(number)
        } else {
            buttonsDown.remove(number)
        }
        let now = ProcessInfo.processInfo.systemUptime
        let at = position(now: now)
        let count: Int64
        if down {
            if let last = lastClick, last.button == number, now - last.time < doubleClickInterval,
                abs(last.at.x - at.x) <= Self.clickSlop, abs(last.at.y - at.y) <= Self.clickSlop
            {
                count = last.count + 1
            } else {
                count = 1
            }
            lastClick = (number, now, at, count)
        } else {
            count = lastClick?.button == number ? lastClick?.count ?? 1 : 1
        }
        let type: CGEventType
        switch number {
        case 0: type = down ? .leftMouseDown : .leftMouseUp
        case 1: type = down ? .rightMouseDown : .rightMouseUp
        default: type = down ? .otherMouseDown : .otherMouseUp
        }
        let button = CGMouseButton(rawValue: UInt32(number)) ?? .center
        guard let event = CGEvent(mouseEventSource: source, mouseType: type, mouseCursorPosition: at, mouseButton: button)
        else { return }
        event.setIntegerValueField(.mouseEventClickState, value: count)
        if number >= 2 {
            event.setIntegerValueField(.mouseEventButtonNumber, value: Int64(number))
        }
        event.flags = flags
        event.post(tap: .cghidEventTap)
    }

    /// Windows' wheel units, kept until they make whole lines, so a smooth wheel that sends a few
    /// at a time still scrolls.
    private func wheel(dx: Int32, dy: Int32) {
        wheelRest.x = wheelRest.x &+ dx
        wheelRest.y = wheelRest.y &+ dy
        let lines = (x: wheelRest.x / Self.wheelUnitsPerLine, y: wheelRest.y / Self.wheelUnitsPerLine)
        wheelRest.x -= lines.x * Self.wheelUnitsPerLine
        wheelRest.y -= lines.y * Self.wheelUnitsPerLine
        guard lines.x != 0 || lines.y != 0 else { return }
        guard
            let event = CGEvent(
                scrollWheelEvent2Source: source, units: .line, wheelCount: 2,
                // A Mac's horizontal wheel counts scrolling left as positive.
                wheel1: lines.y, wheel2: -lines.x, wheel3: 0)
        else { return }
        event.flags = flags
        event.post(tap: .cghidEventTap)
    }
}
