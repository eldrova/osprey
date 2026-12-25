import AppKit

/// A borderless panel that takes keys without activating the app, so Esc works and the
/// frontmost app stays frontmost.
final class StatusPanel: NSPanel {
    var onCancel: (() -> Void)?

    init() {
        super.init(
            contentRect: .zero,
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: true)
        isFloatingPanel = true
        level = .popUpMenu
        hidesOnDeactivate = false
        isReleasedWhenClosed = false
        isOpaque = false
        backgroundColor = .clear
        hasShadow = true
        collectionBehavior = [.moveToActiveSpace, .fullScreenAuxiliary, .transient]
    }

    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { false }

    override func cancelOperation(_ sender: Any?) {
        onCancel?()
    }
}

/// The system settings the panel follows. A closure holds the source, so `--self-test` can reach
/// each branch without changing a system setting.
struct PanelAccessibility: Equatable {
    var reduceTransparency: Bool

    static var current: PanelAccessibility {
        PanelAccessibility(
            reduceTransparency: NSWorkspace.shared.accessibilityDisplayShouldReduceTransparency)
    }
}

/// What the panel shows.
enum PanelContent: Equatable {
    case idle(IdleModel)
    case send(SendModel)
    case incoming(IncomingModel)
    case pair(PairModel)
    case settings(SettingsModel)
}

/// What the panel's controls do. `SendCoordinator` fills these in.
struct PanelActions {
    var select: (String) -> Void
    var chooseFile: () -> Void
    var sendClipboard: () -> Void
    /// Each takes the dropped paths, and returns false to refuse them.
    var drop: ([String]) -> Bool
    var statusDrop: ([String]) -> Bool
    var canDrop: () -> Bool
    var cancel: () -> Void
    var retry: () -> Void
    var dismiss: () -> Void
    var accept: (UInt64) -> Void
    var decline: (UInt64) -> Void
    var openFolder: () -> Void
    var openLink: () -> Void
    var showSettings: () -> Void = {}
    var hideSettings: () -> Void = {}
    var toggleVisible: () -> Void = {}
    var addDevice: () -> Void = {}
    var pairWith: (String) -> Void = { _ in }
    var submitCode: (String) -> Void = { _ in }
    var cancelPairing: () -> Void = {}
    var retryPairing: () -> Void = {}
    var setAutoAccept: (String, Bool) -> Void = { _, _ in }
    var setAllowControl: (String, Bool) -> Void = { _, _ in }
    var forget: (String) -> Void = { _ in }
    var forgetAll: () -> Void = {}
    /// Rename in a paired device's row, by device id.
    var startRename: (String) -> Void = { _ in }
    /// Each change in the rename field, kept outside the view, which a rebuild replaces.
    var renameChanged: (String) -> Void = { _ in }
    /// Enter or the check: the field's text.
    var saveName: (String) -> Void = { _ in }
    var cancelRename: () -> Void = {}
    /// What the rename field holds so far.
    var renameDraft: () -> String = { "" }
    var toggleTheme: () -> Void = {}
    var chooseFolder: () -> Void = {}
    var toggleOpenAtLogin: () -> Void = {}
}

/// Takes files dropped on the status item. A menu bar window is not ours to subclass, and an
/// `NSWindow` hands the dragging calls to its delegate.
final class StatusDropTarget: NSObject, NSWindowDelegate, NSDraggingDestination {
    var canDrop: () -> Bool = { false }
    var onDrop: ([String]) -> Bool = { _ in false }
    /// Whether files are over the icon, so it can light up.
    var onHover: (Bool) -> Void = { _ in }

    func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        guard canDrop(), !SendItems.files(on: sender.draggingPasteboard).isEmpty else { return [] }
        onHover(true)
        return .copy
    }

    func draggingExited(_ sender: NSDraggingInfo?) {
        onHover(false)
    }

    func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        onHover(false)
        return onDrop(SendItems.files(on: sender.draggingPasteboard))
    }
}

/// Owns the status item and the panel below it. While the panel is closed nothing runs: the
/// outside-click monitor exists only while it is open, and the content is built on opening.
final class PanelController: NSObject, NSWindowDelegate {
    let statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
    let panel = StatusPanel()
    let surface = NSVisualEffectView()
    var accessibility: () -> PanelAccessibility = { .current }
    /// Runs after each draw of the content, on behalf of `--self-test`.
    var onContentDraw: (() -> Void)?
    var actions: PanelActions? {
        didSet {
            statusDrop.canDrop = { [weak self] in self?.actions?.canDrop() ?? false }
            statusDrop.onDrop = { [weak self] in self?.actions?.statusDrop($0) ?? false }
        }
    }
    /// Runs when an open panel closes, whatever closed it.
    var onClose: (() -> Void)?
    /// Runs when a closed panel opens, whatever opened it.
    var onOpen: (() -> Void)?
    let statusDrop = StatusDropTarget()
    private(set) var content: PanelSurface?
    /// The whole percent the ring shows, and nil with no ring.
    private(set) var ringPercent: Int?
    private var model = PanelContent.idle(.empty)
    private var outsideClicks: Any?
    /// A press outside can be the start of a drag towards the panel, so the panel stays until
    /// the release, or for good once the files arrive here.
    private var closeOnRelease = false

    override init() {
        super.init()
        panel.delegate = self
        panel.onCancel = { [weak self] in self?.close() }
        // The panel appears at once, so Reduce Motion only removes the press scale (see
        // `PanelControl.drawPressable`). The sketch's fade
        // and scale are left out: a window fade stayed at alpha 0 on a locked screen, and an
        // invisible panel is far worse than a missing fade.
        panel.animationBehavior = .none
        surface.material = .popover
        surface.blendingMode = .behindWindow
        surface.state = .active
        surface.maskImage = Self.roundedMask(radius: Metrics.panelRadius)
        panel.contentView = surface

        NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated { self?.refresh() }
        }

        if let button = statusItem.button {
            button.image = Icon.arrows.templateImage(size: 17)
            button.setAccessibilityLabel(UIString.statusOpenPanel.text)
            button.target = self
            button.action = #selector(toggle)
            button.sendAction(on: [.leftMouseDown, .rightMouseDown])
        }
        statusDrop.onHover = { [weak self] in self?.statusItem.button?.highlight($0 || self?.isOpen == true) }
        // The status item has its window on the next turn of the run loop.
        DispatchQueue.main.async { [weak self] in
            MainActor.assumeIsolated { self?.acceptDrops() }
        }
    }

    private func acceptDrops() {
        guard let window = statusItem.button?.window else { return }
        window.registerForDraggedTypes([.fileURL])
        window.delegate = statusDrop
    }

    var isOpen: Bool { panel.isVisible }

    /// The app's own theme over the system's, on the panel window only, so dialogs, alerts and
    /// the status item keep the system's appearance. Nil follows the system.
    var theme: PanelTheme? {
        didSet {
            guard theme != oldValue else { return }
            panel.appearance = theme?.appearance
            refresh()
        }
    }

    /// The status button in screen coordinates.
    var iconFrame: NSRect? {
        guard let button = statusItem.button, let window = button.window else { return nil }
        return window.convertToScreen(button.convert(button.bounds, to: nil))
    }

    /// The status item's menu, which a right-click or a Control-click opens. Quit ends the app
    /// through `terminate`, so `applicationWillTerminate` stops the core, which cancels every
    /// transfer and tells the peer.
    private(set) lazy var statusMenu: NSMenu = {
        let menu = NSMenu()
        endControlItem.target = self
        endControlItem.isHidden = true
        menu.addItem(endControlItem)
        let quit = NSMenuItem(
            title: UIString.statusQuit.text,
            action: #selector(NSApplication.terminate(_:)),
            keyEquivalent: "q")
        quit.target = NSApp
        menu.addItem(quit)
        return menu
    }()

    private let endControlItem = NSMenuItem(
        title: UIString.statusEndControl.text, action: #selector(endControlPressed), keyEquivalent: "")

    /// A paired PC is using this Mac's keyboard and mouse: the icon shows filled, and the menu
    /// can end it.
    var controlled = false {
        didSet {
            guard controlled != oldValue else { return }
            endControlItem.isHidden = !controlled
            if ringPercent == nil {
                statusItem.button?.image = restingIcon
            }
        }
    }

    /// The status icon with no transfer running.
    private var restingIcon: NSImage {
        controlled ? Icon.arrows.activeTemplateImage(size: 17) : Icon.arrows.templateImage(size: 17)
    }
    var onEndControl: () -> Void = {}

    @objc private func endControlPressed() {
        onEndControl()
    }

    @objc func toggle() {
        if let event = NSApp.currentEvent,
            event.type == .rightMouseDown
                || (event.type == .leftMouseDown && event.modifierFlags.contains(.control))
        {
            showMenu()
            return
        }
        if isOpen {
            close()
        } else {
            open()
        }
    }

    /// The menu shows only while it tracks: with `menu` left set, every left click would open
    /// the menu instead of the panel.
    private func showMenu() {
        close()
        guard let button = statusItem.button else { return }
        statusItem.menu = statusMenu
        button.performClick(nil)
        statusItem.menu = nil
    }

    /// Shows `model` now if the panel is open, and at the next opening if it is not.
    ///
    /// Progress arrives ten times a second and goes into the view on show. Rebuilding it would
    /// lose a click on Cancel between its press and its release.
    func update(_ model: PanelContent) {
        guard model != self.model else { return }
        self.model = model
        if isOpen, let view = content as? TransferView, case .send(let send) = model,
            view.takes(send)
        {
            view.model = send
        } else {
            refresh()
        }
    }

    /// The ring around the status icon, which shows with the panel closed too.
    func setRing(_ fraction: Double?) {
        let percent = fraction.map { Int($0 * 100) }
        guard percent != ringPercent else { return }
        ringPercent = percent
        let button = statusItem.button
        button?.image = percent.map { Icon.ringImage(fraction: Double($0) / 100) } ?? restingIcon
        button?.setAccessibilityValue(fraction?.formatted(.percent.precision(.fractionLength(0))))
    }

    /// Rebuilds the content of an open panel, whose top stays where it is.
    func refresh() {
        guard isOpen else { return }
        build()
    }

    /// The content goes in after the frame, since the window resizes `surface` to fit.
    private func build() {
        let view = makeContent()
        view.onDraw = { [weak self] in self?.onContentDraw?() }
        if let icon = iconFrame {
            let screen = statusItem.button?.window?.screen ?? NSScreen.main
            panel.setFrame(
                PanelPlacement.frame(
                    size: view.frame.size,
                    icon: icon,
                    visible: screen?.visibleFrame ?? icon),
                display: false)
        }
        content?.removeFromSuperview()
        surface.addSubview(view)
        content = view
        if let target = view.keyTarget {
            panel.makeKey()
            panel.makeFirstResponder(target)
        }
    }

    private func makeContent() -> PanelSurface {
        let solid = accessibility().reduceTransparency
        switch model {
        case .idle(let idle):
            let view = IdleView(model: idle, solid: solid, actions: actions)
            view.onDragEntered = { [weak self] in self?.closeOnRelease = false }
            return view
        case .send(let send):
            return TransferView(model: send, solid: solid, actions: actions)
        case .incoming(let incoming):
            return IncomingView(model: incoming, solid: solid, actions: actions)
        case .pair(let pair):
            return PairView(model: pair, solid: solid, actions: actions)
        case .settings(let settings):
            return SettingsView(model: settings, solid: solid, actions: actions)
        }
    }

    /// `takingKeys` false is for a panel nobody asked for, such as a failed send: whatever the
    /// person is typing stays in the app they are typing in.
    func open(takingKeys: Bool = true) {
        guard !isOpen, iconFrame != nil else { return }
        build()
        if takingKeys {
            panel.makeKeyAndOrderFront(nil)
        } else {
            panel.orderFrontRegardless()
        }
        // The button clears its highlight when the press ends. Tracking a press is not the
        // default run loop mode, so this runs after that.
        RunLoop.current.perform(inModes: [.default]) { [weak self] in
            MainActor.assumeIsolated {
                guard let self, self.isOpen else { return }
                self.statusItem.button?.highlight(true)
            }
        }
        // A global monitor sees only clicks that go to other apps, and needs no permission.
        outsideClicks = NSEvent.addGlobalMonitorForEvents(
            matching: [.leftMouseDown, .leftMouseUp, .rightMouseDown, .otherMouseDown]
        ) { [weak self] event in
            let type = event.type
            MainActor.assumeIsolated { self?.pressedOutside(type) }
        }
        onOpen?()
    }

    private func pressedOutside(_ type: NSEvent.EventType) {
        switch type {
        case .leftMouseDown: closeOnRelease = true
        case .leftMouseUp: if closeOnRelease { close() }
        default: close()
        }
    }

    func close() {
        let wasOpen = isOpen
        closeOnRelease = false
        if let outsideClicks {
            NSEvent.removeMonitor(outsideClicks)
            self.outsideClicks = nil
        }
        panel.orderOut(nil)
        statusItem.button?.highlight(false)
        if wasOpen {
            onClose?()
        }
    }

    func windowDidResignKey(_ notification: Notification) {
        // A press on our own icon must reach `toggle` with the panel still open, or it reopens.
        if let event = NSApp.currentEvent,
            event.type == .leftMouseDown || event.type == .rightMouseDown,
            event.window === statusItem.button?.window
        {
            return
        }
        // A click in another app takes the keyboard on its press. See `closeOnRelease`.
        if NSEvent.pressedMouseButtons & 1 != 0 {
            closeOnRelease = true
            return
        }
        close()
    }

    /// Rounds the material, so the window shadow follows the corners.
    private static func roundedMask(radius: CGFloat) -> NSImage {
        let side = radius * 2 + 1
        let image = NSImage(size: NSSize(width: side, height: side), flipped: false) { rect in
            NSColor.black.setFill()
            NSBezierPath(roundedRect: rect, xRadius: radius, yRadius: radius).fill()
            return true
        }
        image.capInsets = NSEdgeInsets(top: radius, left: radius, bottom: radius, right: radius)
        image.resizingMode = .stretch
        return image
    }
}
