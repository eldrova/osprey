import AppKit

/// What the settings view changes through the core. `--self-test` and the tests put a stand-in
/// here, because neither may start the real core. Each call that can fail says whether it worked.
protocol PeerListCore: AnyObject {
    func setAutoAccept(_ deviceID: String, _ on: Bool) -> Bool
    func setAllowControl(_ deviceID: String, _ on: Bool) -> Bool
    /// Names a paired device on this Mac only; nil gives it its own name back.
    func setName(_ deviceID: String, _ name: String?) -> Bool
    func forget(_ deviceID: String) -> Bool
    func setDestination(_ path: String)
}

struct SettingsModel: Equatable {
    var devices: [PairedDevice]
    /// What a person reads for the receive folder.
    var folder: String
    /// A change that did not go through.
    var notice: String? = nil
    /// Nil leaves the switch out, in a run with no login item to change.
    var openAtLogin: LoginStart? = nil
    /// Under the switch: a refused change, or where to allow it.
    var loginNotice: String? = nil
    /// Under the control switches: where to allow posting input, while one is on and the
    /// system does not let the app.
    var accessNotice: String? = nil
    /// The device id of the row being renamed.
    var renaming: String? = nil

    static let sample = SettingsModel(
        devices: [
            PairedDevice(
                deviceID: String(repeating: "a", count: 64),
                name: "MASAÜSTÜ-PC",
                os: "windows",
                autoAccept: true,
                allowControl: true),
            PairedDevice(
                deviceID: String(repeating: "b", count: 64),
                name: "İSTANBUL-ŞİŞLİ-OFİS-BİLGİSAYARI-ÇOK-UZUN-BİR-İSİM",
                os: "windows",
                autoAccept: false),
            PairedDevice(
                deviceID: String(repeating: "c", count: 64),
                name: "\u{202E}gpj.exe",
                os: "macos",
                autoAccept: false),
        ],
        folder: UIString.doneDownloads.text,
        openAtLogin: .on)
}

/// One paired device: its name, and its auto-accept switch, Rename and Remove beside it. While
/// it is renamed, a field takes the name's place, the hint the switch's line, and Rename turns
/// into Save.
final class PairedRow: PanelElement, NSTextFieldDelegate {
    private static let controlGap: CGFloat = 6
    private static let iconSize = Metrics.headHeight
    private static let fieldHeight: CGFloat = 17
    /// The box around the field reaches this far past the text, left and right.
    private static let boxInset: CGFloat = 5

    private let device: PairedDevice
    private let name: String
    private let remove: IconButton
    private let toggle: PanelSwitch
    private let rename: IconButton
    /// The name being typed, while this row is renamed.
    let field: NSTextField?
    private let actions: PanelActions?

    init(device: PairedDevice, renaming: Bool, actions: PanelActions?) {
        self.device = device
        self.actions = actions
        name = device.shownName.text
        remove = IconButton(
            frame: .zero, icon: .close, label: UIString.settingsRemoveDevice(peer: name))
        toggle = PanelSwitch(
            frame: .zero,
            isOn: device.autoAccept,
            label: UIString.settingsAutoAcceptDevice(peer: name))
        rename = IconButton(
            frame: .zero,
            icon: renaming ? .check : .pencil,
            label: renaming ? UIString.settingsSaveName.text : UIString.settingsRenameDevice(peer: name))
        if renaming {
            let field = NSTextField(string: actions?.renameDraft() ?? device.shownName.plain)
            field.isBordered = false
            field.drawsBackground = false
            field.focusRingType = .none
            field.font = Fonts.name
            field.textColor = Palette.ink
            field.usesSingleLineMode = true
            field.cell?.isScrollable = true
            field.cell?.wraps = false
            field.placeholderString = device.ownName.plain
            field.setAccessibilityLabel(UIString.settingsNameEntry.text)
            self.field = field
        } else {
            field = nil
        }
        super.init(frame: .zero, role: .group, label: name)

        if let forget = actions?.forget {
            remove.onPress = { forget(device.deviceID) }
        }
        if let set = actions?.setAutoAccept {
            toggle.onPress = { set(device.deviceID, !device.autoAccept) }
        }
        if let actions {
            if let field {
                rename.onPress = { [weak field] in actions.saveName(field?.stringValue ?? "") }
            } else {
                rename.onPress = { actions.startRename(device.deviceID) }
            }
        }
        addSubview(toggle)
        addSubview(rename)
        addSubview(remove)
        if let field {
            field.delegate = self
            addSubview(field)
        }
    }

    private var textX: CGFloat {
        Metrics.rowInset + Metrics.avatar + Metrics.avatarGap
    }

    private var textWidth: CGFloat {
        bounds.width - textX - 2 * Self.iconSize - 3 * Self.controlGap - Metrics.switchSize.width
    }

    /// The top of the name's line, with the line under it below.
    private var lines: CGFloat {
        (bounds.height - 2 * Metrics.line) / 2
    }

    override func resizeSubviews(withOldSize oldSize: NSSize) {
        super.resizeSubviews(withOldSize: oldSize)
        let side = Self.iconSize
        let removeFrame = NSRect(
            x: bounds.width - side, y: (bounds.height - side) / 2, width: side, height: side)
        remove.frame = removeFrame
        let renameFrame = removeFrame.offsetBy(dx: -side - Self.controlGap, dy: 0)
        rename.frame = renameFrame
        toggle.frame = NSRect(
            x: renameFrame.minX - Self.controlGap - Metrics.switchSize.width,
            y: (bounds.height - Metrics.switchSize.height) / 2,
            width: Metrics.switchSize.width,
            height: Metrics.switchSize.height)
        field?.frame = NSRect(
            x: textX,
            y: lines - 0.5 + (Metrics.line - Self.fieldHeight) / 2,
            width: textWidth - Self.boxInset,
            height: Self.fieldHeight)
    }

    override func draw(_ dirtyRect: NSRect) {
        let top = (bounds.height - Metrics.avatar) / 2
        let circle = NSRect(
            x: Metrics.rowInset, y: top, width: Metrics.avatar, height: Metrics.avatar)
        Palette.control.setFill()
        NSBezierPath(ovalIn: circle).fill()
        let inset = (Metrics.avatar - Metrics.avatarIcon) / 2
        device.kind.icon.draw(in: circle.insetBy(dx: inset, dy: inset), color: Palette.ink)

        let sub = NSRect(
            x: textX, y: lines + Metrics.line + 0.5, width: textWidth, height: Metrics.line)
        if field != nil {
            // The field draws only its text, so the box is drawn here, as a render needs it.
            let box = NSRect(
                x: textX - Self.boxInset,
                y: lines - 3,
                width: textWidth + Self.boxInset,
                height: Metrics.line + 5)
            let path = NSBezierPath(roundedRect: box.insetBy(dx: 0.5, dy: 0.5), xRadius: 6, yRadius: 6)
            Palette.control.setFill()
            path.fill()
            path.lineWidth = 1
            Palette.accent.setStroke()
            path.stroke()
            UIString.settingsRenameHint.text.draw(in: sub, font: Fonts.sub, color: Palette.mute)
            return
        }
        name.draw(
            in: NSRect(x: textX, y: lines - 0.5, width: textWidth, height: Metrics.line),
            font: Fonts.name,
            color: Palette.ink)
        UIString.settingsAutoAccept.text.draw(in: sub, font: Fonts.sub, color: Palette.mute)
    }

    func controlTextDidChange(_ notification: Notification) {
        actions?.renameChanged(field?.stringValue ?? "")
    }

    /// Enter saves and Escape gives up, and neither reaches the panel, which Escape would close.
    func control(_ control: NSControl, textView: NSTextView, doCommandBy selector: Selector) -> Bool {
        switch selector {
        case #selector(NSResponder.insertNewline(_:)):
            actions?.saveName(field?.stringValue ?? "")
            return true
        case #selector(NSResponder.cancelOperation(_:)):
            actions?.cancelRename()
            return true
        default:
            return false
        }
    }
}

/// Paired devices, the receive folder and the start at login. The sketch has no settings view, so this takes its
/// head, rows and footer line.
final class SettingsView: PanelSurface {
    private static let backSpace: CGFloat = 4
    private static let sectionGap: CGFloat = 4
    private static let changeWidth: CGFloat = 92

    let model: SettingsModel
    private var renameField: NSTextField?
    private var sectionY: CGFloat = 0
    private var folderY: CGFloat = 0
    private var noticeY: CGFloat?
    private var loginNoticeY: CGFloat?
    private var accessNoticeY: CGFloat?

    /// With no `actions`, as in a render, it only draws.
    init(model: SettingsModel, solid: Bool = false, actions: PanelActions? = nil) {
        self.model = model
        super.init(solid: solid)

        let inner = Metrics.panelWidth - 2 * Metrics.padding
        var y = Metrics.padding
        let back = IconButton(
            frame: NSRect(
                x: Metrics.padding,
                y: y,
                width: Metrics.headHeight,
                height: Metrics.headHeight),
            icon: .back,
            label: UIString.settingsBack.text)
        back.onPress = actions?.hideSettings
        addSubview(back)
        y += Metrics.headHeight + Metrics.headGap

        sectionY = y
        y += Metrics.subLine + Self.sectionGap
        if model.devices.isEmpty {
            y += Metrics.subLine + Metrics.rowGap
        } else {
            let rows = model.devices.map {
                PairedRow(device: $0, renaming: $0.deviceID == model.renaming, actions: actions)
            }
            renameField = rows.lazy.compactMap(\.field).first
            let list = RowColumn.view(rows, y: y, width: inner)
            addSubview(list)
            y += min(list.frame.height, RowColumn.height(rows: Metrics.visibleRows))
            // Under the rows, outside the scrolling, whatever is on show.
            y += Metrics.headGap
            let removeAll = ActionButton(
                frame: NSRect(x: Metrics.padding, y: y, width: inner, height: Metrics.buttonHeight),
                title: UIString.settingsRemoveAll.text)
            removeAll.onPress = actions?.forgetAll
            addSubview(removeAll)
            y += Metrics.buttonHeight
        }
        if model.notice != nil {
            y += Metrics.rowGap
            noticeY = y
            y += Metrics.subLine
        }
        // Only a Windows PC controls a Mac, so only its devices get the switch.
        let controllers = model.devices.filter { $0.os == "windows" }
        if !controllers.isEmpty {
            y += Metrics.rowGap
        }
        for device in controllers {
            let set = actions?.setAllowControl
            addSubview(
                PanelFooter(
                    frame: NSRect(x: 0, y: y, width: Metrics.panelWidth, height: PanelFooter.height),
                    label: UIString.settingsControlDevice(peer: device.shownName.forTitle.text),
                    isOn: device.allowControl,
                    onToggle: set.map { set in { set(device.deviceID, !device.allowControl) } }))
            y += PanelFooter.height
        }
        if model.accessNotice != nil, !controllers.isEmpty {
            accessNoticeY = y - Metrics.footPadding
            y += Metrics.subLine - Metrics.footPadding
        }
        y += Metrics.blockGap

        folderY = y
        let change = ActionButton(
            frame: NSRect(
                x: Metrics.panelWidth - Metrics.padding - Self.changeWidth,
                y: y + (2 * Metrics.subLine - Metrics.buttonHeight) / 2 + 1,
                width: Self.changeWidth,
                height: Metrics.buttonHeight),
            title: UIString.settingsChange.text)
        change.onPress = actions?.chooseFolder
        addSubview(change)
        y += 2 * Metrics.subLine + 2 + Metrics.padding

        if let openAtLogin = model.openAtLogin {
            addSubview(
                PanelFooter(
                    frame: NSRect(
                        x: 0, y: y, width: Metrics.panelWidth, height: PanelFooter.height),
                    label: UIString.settingsOpenAtLogin.text,
                    isOn: openAtLogin != .off,
                    onToggle: actions?.toggleOpenAtLogin))
            y += PanelFooter.height
            if model.loginNotice != nil {
                // The footer's own bottom padding sits above it.
                loginNoticeY = y - Metrics.footPadding
                y += Metrics.subLine + Metrics.padding - Metrics.footPadding
            }
        }

        setFrameSize(NSSize(width: Metrics.panelWidth, height: ceil(y)))
    }

    /// The rename field takes the keyboard when the view goes on show.
    override var keyTarget: NSView? { renameField }

    override func drawContent() {
        let width = bounds.width - 2 * Metrics.padding
        UIString.idleSettings.text.draw(
            in: NSRect(
                x: Metrics.padding + Metrics.headHeight + Self.backSpace,
                y: Metrics.padding,
                width: width - Metrics.headHeight - Self.backSpace,
                height: Metrics.headHeight),
            font: Fonts.title,
            color: Palette.ink,
            tracking: -0.005 * 13)

        UIString.settingsPairedDevices.text.draw(
            in: NSRect(x: Metrics.padding, y: sectionY, width: width, height: Metrics.subLine),
            font: Fonts.sub,
            color: Palette.mute)
        if model.devices.isEmpty {
            UIString.settingsNoDevices.text.draw(
                in: NSRect(
                    x: Metrics.padding,
                    y: sectionY + Metrics.subLine + Self.sectionGap,
                    width: width,
                    height: Metrics.subLine),
                font: Fonts.body,
                color: Palette.ink)
        }
        if let notice = model.notice, let noticeY {
            notice.draw(
                in: NSRect(x: Metrics.padding, y: noticeY, width: width, height: Metrics.subLine),
                font: Fonts.sub,
                color: Palette.danger)
        }

        if let notice = model.accessNotice, let accessNoticeY {
            notice.draw(
                in: NSRect(x: Metrics.padding, y: accessNoticeY, width: width, height: Metrics.subLine),
                font: Fonts.sub,
                color: Palette.danger)
        }

        if let notice = model.loginNotice, let loginNoticeY {
            notice.draw(
                in: NSRect(x: Metrics.padding, y: loginNoticeY, width: width, height: Metrics.subLine),
                font: Fonts.sub,
                color: Palette.danger)
        }

        Palette.line.setFill()
        NSRect(x: 0, y: folderY - 6, width: bounds.width, height: 1).fill(using: .sourceOver)
        let textWidth = width - Self.changeWidth - Metrics.buttonGap
        UIString.settingsReceiveFolder.text.draw(
            in: NSRect(x: Metrics.padding, y: folderY + 1, width: textWidth, height: Metrics.subLine),
            font: Fonts.sub,
            color: Palette.mute)
        model.folder.draw(
            in: NSRect(
                x: Metrics.padding,
                y: folderY + 1 + Metrics.subLine,
                width: textWidth,
                height: Metrics.subLine),
            font: Fonts.name,
            color: Palette.ink)
    }
}
