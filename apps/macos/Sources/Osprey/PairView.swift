import AppKit

/// What the Pairing state shows.
struct PairModel: Equatable {
    var phase: PairFlow.Phase
    /// Devices in their visible mode. The other side shows a code, and this side types it, so
    /// these rows are how a person picks that side.
    var nearby: [Device]

    init(phase: PairFlow.Phase, nearby: [Device] = []) {
        self.phase = phase
        // Only the code view lists them, so a change elsewhere does not rebuild a code entry.
        if case .code = phase {
            self.nearby = nearby.filter { $0.status == .visible }
        } else {
            self.nearby = []
        }
    }

    static let samplePeer = PeerText("MASAÜSTÜ-PC")

    /// The first line, centred above the code.
    var title: String {
        switch phase {
        case .code: return UIString.idleAddDevice.text
        case .entry(let peer, _), .pairing(let peer, _):
            return UIString.pairTitle(peer: peer.forTitle.text)
        case .paired(let peer): return peer.text
        case .failed: return UIString.pairFailedTitle.text
        }
    }

    /// The line under `title`.
    var detail: String {
        switch phase {
        case .code: return UIString.pairShowCodeHint.text
        case .entry, .pairing: return UIString.pairEnterCodeHint.text
        case .paired: return UIString.idlePairedReady.text
        case .failed(let reason): return reason
        }
    }

    /// The line under the tiles, and whether it reports a failure.
    var below: (text: String, isFailure: Bool) {
        switch phase {
        case .entry(_, let notice?): return (notice, true)
        case .pairing: return (UIString.pairWorking.text, false)
        case .code, .entry: return (UIString.pairCodeValidity.text, false)
        case .paired, .failed: return ("", false)
        }
    }
}

/// The sketch's six boxes, with a gap after the third.
class CodeTiles: PanelElement {
    static let size = NSSize(width: 278, height: 46)
    private static let tile = NSSize(width: 40, height: 46)
    private static let gap: CGFloat = 6
    private static let middleGap: CGFloat = 8
    private static let font = NSFont.monospacedDigitSystemFont(ofSize: 22, weight: .semibold)

    private(set) var digits: String {
        didSet {
            setAccessibilityValue(digits)
            needsDisplay = true
        }
    }
    /// The next box to fill gets the accent, as the sketch's focus ring.
    var showsCaret: Bool { false }

    init(frame: NSRect, digits: String, role: NSAccessibility.Role, label: String) {
        self.digits = digits
        super.init(frame: frame, role: role, label: label)
        setAccessibilityValue(digits)
    }

    func replaceDigits(with text: String) {
        digits = text
    }

    override func draw(_ dirtyRect: NSRect) {
        var x: CGFloat = 0
        let characters = Array(digits)
        for index in 0..<PairFlow.codeLength {
            let box = NSRect(x: x, y: 0, width: Self.tile.width, height: Self.tile.height)
            let path = NSBezierPath(
                roundedRect: box, xRadius: Metrics.buttonRadius, yRadius: Metrics.buttonRadius)
            Palette.control.setFill()
            path.fill()
            if showsCaret, index == characters.count {
                let ring = NSBezierPath(
                    roundedRect: box.insetBy(dx: 1, dy: 1),
                    xRadius: Metrics.buttonRadius - 1,
                    yRadius: Metrics.buttonRadius - 1)
                ring.lineWidth = 2
                Palette.accent.setStroke()
                ring.stroke()
            }
            if index < characters.count {
                String(characters[index]).draw(
                    in: box, font: Self.font, color: Palette.ink, alignment: .center)
            }
            x += Self.tile.width + Self.gap + (index == 2 ? Self.middleGap : 0)
        }
    }
}

/// The boxes as a place to type. The core gets the code at the sixth digit, so the view needs no
/// button beyond the sketch's one Cancel.
final class CodeEntry: CodeTiles {
    private static let backspace: UInt16 = 51
    private static let escape: UInt16 = 53

    var onComplete: ((String) -> Void)?

    override var showsCaret: Bool { true }
    override var acceptsFirstResponder: Bool { true }

    init(frame: NSRect, label: String) {
        super.init(frame: frame, digits: "", role: .textField, label: label)
    }

    override func keyDown(with event: NSEvent) {
        let plain = event.modifierFlags.intersection([.command, .control, .option]).isEmpty
        if event.keyCode == Self.escape {
            // Esc reaches a window by itself only with no view holding the keyboard.
            window?.cancelOperation(nil)
        } else if event.keyCode == Self.backspace, plain {
            replaceDigits(with: String(digits.dropLast()))
        } else if plain, let text = event.characters, !text.isEmpty,
            text.allSatisfy(Self.isDigit)
        {
            take(text)
        } else {
            super.keyDown(with: event)
        }
    }

    /// A key equivalent, because nothing here has an Edit menu.
    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        guard event.modifierFlags.intersection(.deviceIndependentFlagsMask) == .command,
            event.charactersIgnoringModifiers == "v",
            let text = NSPasteboard.general.string(forType: .string)
        else { return super.performKeyEquivalent(with: event) }
        replaceDigits(with: "")
        take(String(text.filter(Self.isDigit)))
        return true
    }

    private static func isDigit(_ character: Character) -> Bool {
        character.isASCII && character.isNumber
    }

    /// A full code goes once, and the boxes empty. A refusal that changes nothing on show, such
    /// as a second unreachable try, rebuilds nothing, and a full code left in the boxes would
    /// then go again with every key, each time spending one of the other side's attempts.
    func take(_ text: String) {
        let joined = String((digits + text).prefix(PairFlow.codeLength))
        guard joined.count == PairFlow.codeLength else { return replaceDigits(with: joined) }
        replaceDigits(with: "")
        onComplete?(joined)
    }
}

/// The Pairing state of docs/ui-sketch.html.
final class PairView: PanelSurface {
    private static let pinGap: CGFloat = 14
    private static let pinBelow: CGFloat = 6
    private static let leadingGap: CGFloat = 12
    private static let textWidth =
        Metrics.panelWidth - 2 * Metrics.padding - Metrics.avatar - leadingGap

    let model: PairModel
    private var entry: CodeEntry?
    private var leadHeight: CGFloat = Metrics.avatar
    private var belowY: CGFloat = 0

    override var keyTarget: NSView? { entry }

    /// With no `actions`, as in a render, it only draws.
    init(
        model: PairModel, solid: Bool = false, actions: PanelActions? = nil, typed: String? = nil
    ) {
        self.model = model
        super.init(solid: solid)
        setAccessibilityElement(true)
        setAccessibilityRole(.group)
        setAccessibilityLabel([model.title, model.detail].joined(separator: ", "))

        let inner = Metrics.panelWidth - 2 * Metrics.padding
        var y = Metrics.padding
        switch model.phase {
        case .paired, .failed:
            leadHeight = max(
                Metrics.avatar,
                (Metrics.line
                    + model.detail.wrappedHeight(
                        width: Self.textWidth, font: Fonts.sub, lineHeight: Metrics.subLine)
                ).rounded(.up))
            y += leadHeight
        case .code(let code), .pairing(_, let code):
            y += Metrics.line + Metrics.subLine + Self.pinGap
            addSubview(
                CodeTiles(
                    frame: tilesFrame(y: y),
                    digits: code,
                    role: .staticText,
                    label: UIString.pairCodeLabel(code: code)))
            y = pastTiles(y)
        case .entry:
            y += Metrics.line + Metrics.subLine + Self.pinGap
            let entry = CodeEntry(frame: tilesFrame(y: y), label: UIString.pairEnterCodeHint.text)
            entry.onComplete = actions?.submitCode
            if let typed {
                entry.replaceDigits(with: typed)
            }
            addSubview(entry)
            self.entry = entry
            y = pastTiles(y)
        }
        if !model.nearby.isEmpty {
            y += Metrics.blockGap
            let list = nearbyList(y: y, width: inner, actions: actions)
            addSubview(list)
            y += list.frame.height
        }
        y += Metrics.blockGap
        y = addButtons(y: y, inner: inner, actions: actions)
        setFrameSize(NSSize(width: Metrics.panelWidth, height: ceil(y)))
    }

    private func tilesFrame(y: CGFloat) -> NSRect {
        NSRect(
            x: (Metrics.panelWidth - CodeTiles.size.width) / 2,
            y: y,
            width: CodeTiles.size.width,
            height: CodeTiles.size.height)
    }

    private func pastTiles(_ y: CGFloat) -> CGFloat {
        belowY = y + CodeTiles.size.height + Self.pinBelow
        return belowY + Metrics.subLine
    }

    private func nearbyList(y: CGFloat, width: CGFloat, actions: PanelActions?) -> NSView {
        let rows = model.nearby.map { device in
            let row = DeviceRow(
                frame: .zero,
                icon: device.kind.icon,
                name: device.name.text,
                detail: UIString.pairEnterItsCode.text,
                mark: .unpaired)
            if let pairWith = actions?.pairWith {
                row.onPress = { pairWith(device.id) }
            }
            return row
        }
        return RowColumn.view(rows, y: y, width: width)
    }

    private func addButtons(y: CGFloat, inner: CGFloat, actions: PanelActions?) -> CGFloat {
        let buttons: [(title: String, primary: Bool, press: (() -> Void)?)]
        switch model.phase {
        case .paired:
            buttons = [(UIString.doneClose.text, false, actions?.cancelPairing)]
        case .failed:
            buttons = [
                (UIString.doneClose.text, false, actions?.cancelPairing),
                (UIString.failedRetry.text, true, actions?.retryPairing),
            ]
        case .code, .entry, .pairing:
            buttons = [(UIString.pairCancel.text, false, actions?.cancelPairing)]
        }
        let count = CGFloat(buttons.count)
        let width = ((inner - (count - 1) * Metrics.buttonGap) / count).rounded(.down)
        for (index, button) in buttons.enumerated() {
            let view = ActionButton(
                frame: NSRect(
                    x: Metrics.padding + CGFloat(index) * (width + Metrics.buttonGap),
                    y: y,
                    width: index == buttons.count - 1
                        ? inner - CGFloat(index) * (width + Metrics.buttonGap) : width,
                    height: Metrics.buttonHeight),
                title: button.title,
                primary: button.primary)
            view.onPress = button.press
            addSubview(view)
        }
        return y + Metrics.buttonHeight + Metrics.padding
    }

    override func drawContent() {
        switch model.phase {
        case .paired: drawResult(ok: true)
        case .failed: drawResult(ok: false)
        case .code, .entry, .pairing: drawCentred()
        }
    }

    private func drawCentred() {
        let box = NSRect(
            x: Metrics.padding,
            y: Metrics.padding,
            width: bounds.width - 2 * Metrics.padding,
            height: Metrics.line)
        model.title.draw(in: box, font: Fonts.title, color: Palette.ink, alignment: .center)
        model.detail.draw(
            in: NSRect(x: box.minX, y: box.maxY, width: box.width, height: Metrics.subLine),
            font: Fonts.sub,
            color: Palette.mute,
            alignment: .center)
        let below = model.below
        below.text.draw(
            in: NSRect(x: box.minX, y: belowY, width: box.width, height: Metrics.subLine),
            font: Fonts.sub,
            color: below.isFailure ? Palette.danger : Palette.mute,
            alignment: .center)
    }

    /// As in `TransferView`, whose mark and lines this matches.
    private func drawResult(ok: Bool) {
        let mark = NSRect(
            x: Metrics.padding,
            y: Metrics.padding + (leadHeight - Metrics.avatar) / 2,
            width: Metrics.avatar,
            height: Metrics.avatar)
        (ok ? Palette.okSoft : Palette.dangerSoft).setFill()
        NSBezierPath(ovalIn: mark).fill()
        let inset = (Metrics.avatar - Metrics.avatarIcon) / 2
        (ok ? Icon.check : Icon.warn).draw(
            in: mark.insetBy(dx: inset, dy: inset), color: ok ? Palette.ok : Palette.danger)

        let textX = mark.maxX + Self.leadingGap
        let detailHeight = model.detail.wrappedHeight(
            width: Self.textWidth, font: Fonts.sub, lineHeight: Metrics.subLine)
        let top = Metrics.padding + (leadHeight - Metrics.line - detailHeight) / 2
        model.title.draw(
            in: NSRect(x: textX, y: top, width: Self.textWidth, height: Metrics.line),
            font: Fonts.name,
            color: Palette.ink)
        model.detail.drawWrapped(
            in: NSRect(
                x: textX,
                y: top + Metrics.line - 1,
                width: Self.textWidth,
                height: detailHeight),
            font: Fonts.sub,
            color: Palette.mute,
            lineHeight: Metrics.subLine,
            alignment: .left)
    }
}
