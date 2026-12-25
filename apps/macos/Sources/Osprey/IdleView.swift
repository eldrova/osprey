import AppKit

struct IdleModel: Equatable {
    var devices: [Device]
    var visibleToEveryone: Bool
    /// The row to mark. Nil with one device, which needs no telling apart.
    var selection: String? = nil
    /// Stands in for the drop hint, such as a request to pick a device.
    var notice: String? = nil

    static let empty = IdleModel(devices: [], visibleToEveryone: false)

    /// The sketch's idle state, for `--render-state idle`.
    static let sample = IdleModel(
        devices: [Device(id: "1", name: "MASAÜSTÜ-PC", kind: .desktop, status: .paired)],
        visibleToEveryone: false)

    /// Hard cases together, for `--render-state crowded`: more rows than fit, an unpaired
    /// device, a name too long for its row, marks stacked past the line, a right-to-left name,
    /// and a name that tries to reverse itself.
    static let crowded = IdleModel(
        devices: [
            Device(id: "1", name: "MASAÜSTÜ-PC", kind: .desktop, status: .paired),
            Device(
                id: "2", name: "İSTANBUL-ŞİŞLİ-OFİS-BİLGİSAYARI-ÇOK-UZUN-BİR-İSİM",
                kind: .desktop, status: .paired),
            Device(
                id: "3",
                name: "Z\u{0301}\u{0302}\u{0303}\u{0304}\u{0305}\u{0306}\u{0307}"
                    + "a\u{0323}\u{0324}\u{0325}\u{0326}lgo",
                kind: .laptop, status: .paired),
            Device(id: "4", name: "\u{202E}gpj.exe", kind: .desktop, status: .visible),
            Device(id: "5", name: "حاسوب المكتب", kind: .desktop, status: .visible),
            Device(id: "6", name: "MacBook Air", kind: .laptop, status: .visible),
            Device(id: "7", name: "Salon", kind: .desktop, status: .visible),
        ],
        visibleToEveryone: true)

    /// A drop on the icon waiting for a choice of device, for `--render-state pick`.
    static let pick = IdleModel(
        devices: [
            Device(id: "1", name: "MASAÜSTÜ-PC", kind: .desktop, status: .paired),
            Device(id: "2", name: "MacBook Air", kind: .laptop, status: .paired),
        ],
        visibleToEveryone: false,
        selection: "2",
        notice: UIString.idleChooseDevice.text)
}

/// The idle state of docs/ui-sketch.html, and the empty state when `model` has no device.
final class IdleView: PanelSurface {
    private let actions: PanelActions?
    private let dropArea: DropArea
    /// Files are on their way in, for the panel, which must then not close on the release.
    var onDragEntered: (() -> Void)?

    /// Between the head's icon buttons, the sketch's `.head-btns` gap.
    private static let headButtonGap: CGFloat = 4
    /// Named by the theme a press turns to, which is the other one of what this view draws in.
    private let themeButton = IconButton(frame: .zero, icon: .sun, label: "")

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        nameThemeButton()
    }

    private func nameThemeButton() {
        let label: UIString =
            PanelTheme(of: effectiveAppearance) == .dark ? .idleThemeToLight : .idleThemeToDark
        themeButton.setAccessibilityLabel(label.text)
    }

    /// With no `actions`, as in a render, it only draws.
    init(model: IdleModel, solid: Bool = false, actions: PanelActions? = nil, hot: Bool = false) {
        self.actions = actions
        dropArea = DropArea(frame: .zero, hint: UIString.idleDropHint.text, notice: model.notice)
        dropArea.isHot = hot
        super.init(solid: solid)

        let inner = Metrics.panelWidth - 2 * Metrics.padding
        var y = Metrics.padding

        let gear = IconButton(
            frame: NSRect(
                x: Metrics.panelWidth - Metrics.padding - Metrics.headHeight,
                y: y,
                width: Metrics.headHeight,
                height: Metrics.headHeight),
            icon: .gear,
            label: UIString.idleSettings.text)
        gear.onPress = actions?.showSettings
        addSubview(gear)
        themeButton.frame = NSRect(
            x: gear.frame.minX - Self.headButtonGap - Metrics.headHeight,
            y: y,
            width: Metrics.headHeight,
            height: Metrics.headHeight)
        themeButton.onPress = actions?.toggleTheme
        addSubview(themeButton)
        nameThemeButton()
        y += Metrics.headHeight + Metrics.headGap

        if model.devices.isEmpty {
            let notice = EmptyNotice(
                y: y,
                width: inner,
                title: UIString.emptyTitle.text,
                hint: UIString.emptyHint.text)
            addSubview(notice)
            y += notice.frame.height + Metrics.rowGap
        } else {
            let list = deviceList(model, y: y, width: inner)
            addSubview(list)
            y += list.frame.height + Metrics.rowGap
        }

        let add = DeviceRow(
            frame: NSRect(x: Metrics.padding, y: y, width: inner, height: Metrics.rowHeight),
            icon: .plus,
            name: UIString.idleAddDevice.text,
            detail: UIString.idleAddDeviceHint.text,
            mark: nil)
        add.onPress = actions?.addDevice
        addSubview(add)
        y += Metrics.rowHeight + Metrics.blockGap

        dropArea.frame = NSRect(
            x: Metrics.padding, y: y, width: inner, height: Metrics.dropHeight)
        addSubview(dropArea)
        y += Metrics.dropHeight + Metrics.blockGap

        let buttonWidth = (inner - Metrics.buttonGap) / 2
        let choose = ActionButton(
            frame: NSRect(
                x: Metrics.padding,
                y: y,
                width: buttonWidth,
                height: Metrics.buttonHeight),
            icon: .file,
            title: UIString.idleChooseFile.text)
        choose.onPress = actions?.chooseFile
        addSubview(choose)
        let clipboard = ActionButton(
            frame: NSRect(
                x: Metrics.padding + buttonWidth + Metrics.buttonGap,
                y: y,
                width: buttonWidth,
                height: Metrics.buttonHeight),
            icon: .clip,
            title: UIString.idleSendClipboard.text)
        clipboard.onPress = actions?.sendClipboard
        addSubview(clipboard)
        y += Metrics.buttonHeight + Metrics.padding

        addSubview(
            PanelFooter(
                frame: NSRect(
                    x: 0,
                    y: y,
                    width: Metrics.panelWidth,
                    height: PanelFooter.height),
                label: UIString.idleVisibleToEveryone.text,
                isOn: model.visibleToEveryone,
                onToggle: actions?.toggleVisible))
        y += PanelFooter.height

        setFrameSize(NSSize(width: Metrics.panelWidth, height: ceil(y)))
        if actions != nil {
            registerForDraggedTypes([.fileURL])
        }
    }

    private func deviceList(_ model: IdleModel, y: CGFloat, width: CGFloat) -> NSView {
        let rows = model.devices.map { device in
            let row = DeviceRow(
                frame: .zero,
                icon: device.kind.icon,
                name: device.name.text,
                detail: device.status == .paired
                    ? UIString.idlePairedReady.text : UIString.idleVisibleReady.text,
                mark: device.status == .paired ? .ready : .unpaired,
                selected: device.id == model.selection)
            if let select = actions?.select {
                row.onPress = { select(device.id) }
            }
            return row
        }
        return RowColumn.view(rows, y: y, width: width)
    }

    override func drawContent() {
        UIString.idleDevices.text.draw(
            in: NSRect(
                x: Metrics.padding,
                y: Metrics.padding,
                width: bounds.width - 2 * Metrics.padding - 2 * Metrics.headHeight
                    - Self.headButtonGap - 8,
                height: Metrics.headHeight),
            font: Fonts.title,
            color: Palette.ink,
            tracking: -0.005 * 13)
    }

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        guard actions?.canDrop() == true, !SendItems.files(on: sender.draggingPasteboard).isEmpty
        else { return [] }
        dropArea.isHot = true
        onDragEntered?()
        return .copy
    }

    override func draggingExited(_ sender: NSDraggingInfo?) {
        dropArea.isHot = false
    }

    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        dropArea.isHot = false
        return actions?.drop(SendItems.files(on: sender.draggingPasteboard)) ?? false
    }
}
