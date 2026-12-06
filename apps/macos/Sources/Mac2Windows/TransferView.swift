import AppKit

extension SendMeter {
    static let sample = SendMeter(
        bytesDone: 9_300_000, bytesTotal: 24_600_000, file: PeerText("IMG_2841.jpg"), secondsLeft: 8)

    /// `progress` has no item index, so this counts bytes, where the sketch counts items. It
    /// holds for a folder too, whose item count only the core knows.
    func count(locale: Locale = .autoupdatingCurrent) -> String {
        UIString.transferCount(
            done: LocaleFormat.size(Int64(clamping: bytesDone), locale: locale),
            total: LocaleFormat.size(Int64(clamping: bytesTotal), locale: locale))
    }

    /// Nil until the core can tell, as near the start of a transfer.
    func timeLeft(locale: Locale = .autoupdatingCurrent) -> String? {
        guard let secondsLeft else { return nil }
        if secondsLeft < 60 {
            return UIString.transferSecondsLeft(
                seconds: LocaleFormat.count(Int(secondsLeft), locale: locale))
        }
        let minutes = Int(clamping: secondsLeft / 60 + (secondsLeft % 60 == 0 ? 0 : 1))
        return UIString.transferMinutesLeft(minutes: LocaleFormat.count(minutes, locale: locale))
    }
}

extension SendModel {
    static let samplePeer = Device(id: "1", name: "MASAÜSTÜ-PC", kind: .desktop, status: .paired)

    static func sample(_ phase: SendPhase) -> SendModel {
        SendModel(device: samplePeer, phase: phase)
    }

    /// The first line next to the avatar or the status mark.
    var title: String {
        switch phase {
        case .preparing, .converting, .waiting, .moving, .receiving: return device.name.text
        case .sent(let summary): return UIString.doneSent(summary: summary)
        case .received(let summary, _, _, _): return UIString.doneReceived(summary: summary)
        case .stopped(let message, _): return message
        case .failed: return UIString.failedTitle.text
        }
    }

    var detail: String {
        switch phase {
        case .preparing: return UIString.transferPreparing.text
        case .converting: return UIString.transferConverting.text
        case .waiting: return UIString.transferWaiting.text
        case .moving(let meter):
            return meter.file.map { UIString.transferSendingFile(file: $0.text) }
                ?? UIString.transferPreparing.text
        case .sent: return UIString.donePeerReceived(peer: device.name.text)
        case .receiving(let summary, let meter):
            return UIString.transferReceivingFile(file: meter?.file?.text ?? summary)
        case .received(_, let folder?, true, _):
            return UIString.doneInFolderTextCopied(folder: folder)
        case .received(_, let folder?, false, _): return UIString.doneInFolder(folder: folder)
        case .received(_, nil, true, _): return UIString.doneTextCopied.text
        case .received(_, nil, false, _): return device.name.text
        case .stopped(_, let summary): return summary
        case .failed(let reason, _): return reason
        }
    }
}

/// The bar of the transferring state.
final class ProgressBar: PanelElement {
    var fraction: Double {
        didSet {
            setAccessibilityValue(fraction)
            needsDisplay = true
        }
    }

    init(frame: NSRect, fraction: Double, label: String) {
        self.fraction = fraction
        super.init(frame: frame, role: .progressIndicator, label: label)
        setAccessibilityValue(fraction)
    }

    override func draw(_ dirtyRect: NSRect) {
        let radius = bounds.height / 2
        Palette.control.setFill()
        NSBezierPath(roundedRect: bounds, xRadius: radius, yRadius: radius).fill()
        var fill = bounds
        fill.size.width = bounds.width * fraction
        Palette.accent.setFill()
        NSBezierPath(roundedRect: fill, xRadius: radius, yRadius: radius).fill()
    }
}

/// The waiting, transferring and result views of docs/ui-sketch.html, for either direction.
final class TransferView: PanelSurface {
    private static let leadingGap: CGFloat = 12
    private static let barHeight: CGFloat = 4
    private static let barGap: CGFloat = 12
    private static let metaGap: CGFloat = 6
    /// Room for the text beside the 38-point mark.
    private static let textWidth =
        Metrics.panelWidth - 2 * Metrics.padding - Metrics.avatar - leadingGap

    /// Progress replaces this in place, so the accessible text follows it here: the line
    /// names the file being sent, and VoiceOver must not keep reading the first one.
    var model: SendModel {
        didSet {
            if let fraction = model.phase.fraction {
                bar?.fraction = fraction
            }
            let label = Self.accessibilityText(model)
            if accessibilityLabel() != label {
                setAccessibilityLabel(label)
            }
            if let bar, bar.accessibilityLabel() != model.detail {
                bar.setAccessibilityLabel(model.detail)
            }
            needsDisplay = true
        }
    }
    private var bar: ProgressBar?
    private let leadHeight: CGFloat
    private var well = NSRect.zero

    /// With no `actions`, as in a render, it only draws.
    init(model: SendModel, solid: Bool = false, actions: PanelActions? = nil) {
        self.model = model
        let subHeight = max(
            Metrics.subLine,
            Self.wraps(model.phase)
                ? model.detail.wrappedHeight(
                    width: Self.textWidth, font: Fonts.sub, lineHeight: Metrics.subLine)
                : 0)
        leadHeight = max(Metrics.avatar, (Metrics.line + subHeight).rounded(.up))
        super.init(solid: solid)
        setAccessibilityElement(true)
        setAccessibilityRole(.group)
        setAccessibilityLabel(Self.accessibilityText(model))

        var y = Metrics.padding + leadHeight
        if let fraction = model.phase.fraction {
            y += Self.barGap
            let bar = ProgressBar(
                frame: NSRect(
                    x: Metrics.padding,
                    y: y,
                    width: Metrics.panelWidth - 2 * Metrics.padding,
                    height: Self.barHeight),
                fraction: fraction,
                label: model.detail)
            addSubview(bar)
            self.bar = bar
            y += Self.barHeight + Self.metaGap + Metrics.subLine.rounded()
        }
        if let link = model.phase.link {
            y += Metrics.blockGap
            well = PeerWell.frame(for: link, y: y)
            y += well.height
        }
        y += Metrics.blockGap

        let buttons = Self.buttons(for: model.phase, actions: actions)
        let inner = Metrics.panelWidth - 2 * Metrics.padding
        let count = CGFloat(buttons.count)
        let width = ((inner - (count - 1) * Metrics.buttonGap) / count).rounded(.down)
        for (index, button) in buttons.enumerated() {
            let view = ActionButton(
                frame: NSRect(
                    x: Metrics.padding + CGFloat(index) * (width + Metrics.buttonGap),
                    y: y,
                    // The last takes what rounding left, so the row ends at the padding.
                    width: index == buttons.count - 1
                        ? inner - CGFloat(index) * (width + Metrics.buttonGap) : width,
                    height: Metrics.buttonHeight),
                title: button.title,
                primary: button.primary)
            view.onPress = button.press
            addSubview(view)
        }
        y += Metrics.buttonHeight + Metrics.padding
        setFrameSize(NSSize(width: Metrics.panelWidth, height: y))
    }

    /// True when `next` can go in without a rebuild, because only the numbers changed.
    static func accessibilityText(_ model: SendModel) -> String {
        [model.title, model.detail, model.phase.link?.text]
            .compactMap { $0 }
            .joined(separator: ", ")
    }

    func takes(_ next: SendModel) -> Bool {
        switch (model.phase, next.phase) {
        case (.moving, .moving), (.converting, .converting), (.receiving(_, _?), .receiving(_, _?)):
            return next.device == model.device
        default: return false
        }
    }

    /// A reason is the one thing here a person must read in full.
    private static func wraps(_ phase: SendPhase) -> Bool {
        switch phase {
        case .failed, .received(_, _?, true, _): return true
        default: return false
        }
    }

    private struct Button {
        let title: String
        var primary = false
        let press: (() -> Void)?
    }

    private static func buttons(for phase: SendPhase, actions: PanelActions?) -> [Button] {
        let close = Button(title: UIString.doneClose.text, press: actions?.dismiss)
        switch phase {
        case .preparing, .converting, .waiting, .moving, .receiving:
            return [Button(title: UIString.transferCancel.text, press: actions?.cancel)]
        case .sent, .stopped, .failed(_, canRetry: false):
            return [close]
        case .received(_, let folder, _, let link):
            var buttons = [close]
            if folder != nil {
                buttons.append(
                    Button(
                        title: UIString.doneOpenFolder.text,
                        primary: link == nil,
                        press: actions?.openFolder))
            }
            if link != nil {
                buttons.append(
                    Button(title: UIString.doneOpenLink.text, primary: true, press: actions?.openLink))
            }
            return buttons
        case .failed(_, canRetry: true):
            return [
                close,
                Button(title: UIString.failedRetry.text, primary: true, press: actions?.retry),
            ]
        }
    }

    override func drawContent() {
        let mark = NSRect(
            x: Metrics.padding,
            y: Metrics.padding + (leadHeight - Metrics.avatar) / 2,
            width: Metrics.avatar,
            height: Metrics.avatar)
        drawMark(in: mark)

        let wraps = Self.wraps(model.phase)
        let subHeight = wraps
            ? model.detail.wrappedHeight(
                width: Self.textWidth, font: Fonts.sub, lineHeight: Metrics.subLine)
            : Metrics.subLine
        let textX = mark.maxX + Self.leadingGap
        let top = Metrics.padding + (leadHeight - Metrics.line - subHeight) / 2
        model.title.draw(
            in: NSRect(x: textX, y: top, width: Self.textWidth, height: Metrics.line),
            font: Fonts.name,
            color: Palette.ink)
        let sub = NSRect(
            x: textX, y: top + Metrics.line, width: Self.textWidth, height: subHeight)
        if wraps {
            // A line box of fixed height puts its text a point lower than `draw` does.
            model.detail.drawWrapped(
                in: sub.offsetBy(dx: 0, dy: -1),
                font: Fonts.sub,
                color: Palette.mute,
                lineHeight: Metrics.subLine,
                alignment: .left)
        } else {
            model.detail.draw(in: sub, font: Fonts.sub, color: Palette.mute)
        }

        if let link = model.phase.link {
            PeerWell.draw(link, in: well)
        }
        if let bar {
            let meta = NSRect(
                x: Metrics.padding,
                y: bar.frame.maxY + Self.metaGap,
                width: bounds.width - 2 * Metrics.padding,
                height: Metrics.subLine)
            if let meter = model.phase.meter {
                meter.count().draw(in: meta, font: Fonts.sub, color: Palette.mute)
                meter.timeLeft()?.draw(
                    in: meta, font: Fonts.sub, color: Palette.mute, alignment: .right)
            } else {
                UIString.transferPreparing.text.draw(in: meta, font: Fonts.sub, color: Palette.mute)
            }
        }
    }

    private func drawMark(in rect: NSRect) {
        let inset = (Metrics.avatar - Metrics.avatarIcon) / 2
        let icon = rect.insetBy(dx: inset, dy: inset)
        let circle = NSBezierPath(ovalIn: rect)
        switch model.phase {
        case .preparing, .converting, .waiting, .moving, .receiving:
            Palette.control.setFill()
            circle.fill()
            model.device.kind.icon.draw(in: icon, color: Palette.ink)
        case .sent, .received:
            Palette.okSoft.setFill()
            circle.fill()
            Icon.check.draw(in: icon, color: Palette.ok)
        case .stopped, .failed:
            Palette.dangerSoft.setFill()
            circle.fill()
            Icon.warn.draw(in: icon, color: Palette.danger)
        }
    }
}

/// `--render-state ring`: the status icon at four points, in the colour a template takes.
final class RingSample: PanelSurface {
    private static let stops = [0, 0.25, 0.62, 1]
    private static let cell: CGFloat = 26

    init() {
        super.init(solid: false)
        setFrameSize(NSSize(width: Self.cell * CGFloat(Self.stops.count), height: 24))
    }

    override func draw(_ dirtyRect: NSRect) {
        for (index, stop) in Self.stops.enumerated() {
            let image = Icon.ringImage(fraction: stop)
            let frame = NSRect(
                x: CGFloat(index) * Self.cell + (Self.cell - image.size.width) / 2,
                y: (bounds.height - image.size.height) / 2,
                width: image.size.width,
                height: image.size.height)
            NSGraphicsContext.current?.cgContext.beginTransparencyLayer(auxiliaryInfo: nil)
            image.draw(in: frame)
            Palette.ink.setFill()
            frame.fill(using: .sourceIn)
            NSGraphicsContext.current?.cgContext.endTransparencyLayer()
        }
    }
}
