import AppKit

/// Decides what a drop, a button or a row click sends, and to which device, and owns what the
/// panel shows, for both directions. The panel talks only to this, so `--self-test` runs all of
/// it with no core.
final class SendCoordinator {
    /// Where items came from, which decides whether they may go out without a row click (see
    /// `straightOut`). The Finder's menu counts as the icon: the panel is not in view when a
    /// person picks it.
    enum Source {
        case statusItem
        case panel
    }

    let flow = SendFlow()
    let receive = ReceiveFlow()
    let pairing = PairFlow()
    let visibility = VisibleMode()
    /// Nil keeps Asks to the panel, as in a probe.
    var notifier: AskNotifier? {
        didSet {
            notifier?.onAnswer = { [weak self] in self?.receive.answer($0, accept: $1) }
            notifier?.onOpen = { [weak self] in self?.panel.open() }
        }
    }
    /// Shows a folder. It never opens what is inside, so a received app cannot start from here.
    var showFolder: (String) -> Void = { path in
        NSWorkspace.shared.selectFile(nil, inFileViewerRootedAtPath: path)
    }
    /// Only a press on Open reaches this (FR-17).
    var openURL: (URL) -> Void = { url in
        NSWorkspace.shared.open(url)
    }
    var devices: [Device] = [] {
        didSet { refresh() }
    }
    /// What the settings view lists.
    var paired: [PairedDevice] = [] {
        didSet { refresh() }
    }
    /// Nil until the core is up.
    weak var peers: PeerListCore?
    /// Runs each time the panel opens, after the panel's own work. The directory tries paired
    /// devices at their last known address here. Nil until the core is up.
    var onPanelOpen: (() -> Void)?
    var settings = AppSettings() {
        didSet { panel.theme = settings.theme }
    }
    /// Nil leaves the switch out. Only a real run gets the real one, because a press on it
    /// changes what the system starts.
    var loginItem: LoginItem?
    /// Whether the system lets this app post input, for the settings' notice. In a real run,
    /// `RemoteControl.trusted`.
    var canPostInput: () -> Bool = { true }
    /// Shows the system's Accessibility prompt, after a person turned control on.
    var askForAccess: () -> Void = {}
    /// The core did not start, so nothing will ever show up here.
    var notStarted = false {
        didSet { refresh() }
    }
    /// Runs `done` with the folder a person chose. The real one is `FilePicker.chooseFolder`.
    var pickFolder: @MainActor (_ done: @escaping (URL?) -> Void) -> Void = FilePicker.chooseFolder
    /// A locked screen hides the panel, so an Ask needs its notification there.
    var screenIsLocked: () -> Bool = { ScreenLock.isLocked }
    /// The clipboard of a real run. A stand-in here keeps tests away from the general one.
    var pasteboard: NSPasteboard = .general
    /// Runs `done` with what a person chose. The real one is `FilePicker.choose`.
    var pickFiles: @MainActor (_ done: @escaping ([URL]) -> Void) -> Void = FilePicker.choose
    private let panel: PanelController
    private var selection: String?
    /// Waits for a click on a device, until the panel closes.
    private var pending: SendItems?
    private var notice: String?
    /// The Asks a notification is up for.
    private var notified: Set<UInt64> = []
    /// A kept link is behind something a person started.
    private var linkBehind = false
    private var showsSettings = false
    /// The paired device being renamed in the settings view, and what its field holds. The
    /// draft lives here, because a change to the paired list rebuilds the view.
    private var renaming: String?
    private var renameDraft = ""
    private var settingsNotice: String?
    private var loginNotice: String?

    init(panel: PanelController) {
        self.panel = panel
        panel.actions = PanelActions(
            select: { [weak self] in self?.pick($0) },
            chooseFile: { [weak self] in self?.chooseFile() },
            sendClipboard: { [weak self] in self?.sendClipboard() },
            drop: { [weak self] in self?.received($0, from: .panel) ?? false },
            statusDrop: { [weak self] in self?.received($0, from: .statusItem) ?? false },
            canDrop: { [weak self] in self?.flow.isActive == false },
            cancel: { [weak self] in self?.cancelShown() },
            retry: { [weak self] in self?.flow.retry() },
            dismiss: { [weak self] in self?.dismissShown() },
            accept: { [weak self] in self?.receive.press($0, accept: true) },
            decline: { [weak self] in self?.receive.press($0, accept: false) },
            openFolder: { [weak self] in self?.openFolder() },
            openLink: { [weak self] in self?.openLink() },
            showSettings: { [weak self] in self?.showSettings(true) },
            hideSettings: { [weak self] in self?.showSettings(false) },
            toggleVisible: { [weak self] in self?.visibility.toggle() },
            addDevice: { [weak self] in self?.pairing.begin() },
            pairWith: { [weak self] in self?.pairWith($0) },
            submitCode: { [weak self] in self?.pairing.submit($0) },
            cancelPairing: { [weak self] in self?.pairing.cancel() },
            retryPairing: { [weak self] in self?.pairing.begin() },
            setAutoAccept: { [weak self] in self?.setAutoAccept($0, $1) },
            setAllowControl: { [weak self] in self?.setAllowControl($0, $1) },
            forget: { [weak self] in self?.forget($0) },
            forgetAll: { [weak self] in self?.forgetAll() },
            startRename: { [weak self] in self?.startRename($0) },
            renameChanged: { [weak self] in self?.renameDraft = $0 },
            saveName: { [weak self] in self?.saveName($0) },
            cancelRename: { [weak self] in self?.endRename() },
            renameDraft: { [weak self] in self?.renameDraft ?? "" },
            toggleTheme: { [weak self] in self?.toggleTheme() },
            chooseFolder: { [weak self] in self?.chooseFolder() },
            toggleOpenAtLogin: { [weak self] in self?.toggleOpenAtLogin() })
        panel.onClose = { [weak self] in self?.panelClosed() }
        panel.onOpen = { [weak self] in
            self?.updateNotifications()
            self?.onPanelOpen?()
        }
        flow.onChange = { [weak self] in self?.flowChanged() }
        receive.onChange = { [weak self] in self?.receiveChanged($0) }
        receive.copyText = { [weak self] in self?.copy($0) ?? false }
        receive.copyImage = { [weak self] in self?.copyImage($0) ?? false }
        pairing.visible = visibility
        pairing.onChange = { [weak self] in self?.refresh() }
        visibility.onChange = { [weak self] in self?.refresh() }
        panel.theme = settings.theme
        refresh()
    }

    /// A transfer's event, in either direction. Each flow reads only its own ids.
    func handle(_ event: CoreEvent) {
        flow.handle(event)
        receive.handle(event)
        pairing.handle(event)
    }

    /// Names the view on show, for a probe's log. Holds no peer text.
    var panelState: String {
        switch receive.shown {
        case .incoming: return "incoming"
        case .send(let model): return "\(model.phase)".prefix { $0 != "(" }.description
        default: return flow.model == nil ? "idle" : "send"
        }
    }

    /// The one device, or the selected one of several.
    var target: Device? {
        devices.count == 1 ? devices.first : devices.first { $0.id == selection }
    }

    /// The device items go to without a row click, or nil when they wait for one. A lone device
    /// takes them only if it is a paired one, from any source: a stranger in visible mode can
    /// show up under the name and model of the real device while that one sleeps, and nothing
    /// tells them apart at a glance. With several, a drop, Choose File or Send Clipboard in the
    /// panel goes to the row a person clicked, which a proven device id names, and the icon
    /// never does, since the selection is not in view there. A lone device shows no selection,
    /// so an old click on it counts for nothing. `osprey_ui::send::Coordinator::route` keeps the
    /// same rule on Windows, which has no selected row.
    static func straightOut(devices: [Device], selection: String?, from source: Source) -> Device? {
        if devices.count == 1 {
            return devices.first { $0.status == .paired }
        }
        return source == .panel ? devices.first { $0.id == selection } : nil
    }

    /// Takes what was dropped or chosen. False when a transfer is running.
    @discardableResult
    func received(_ paths: [String], from source: Source) -> Bool {
        route(SendItems(paths: paths), from: source)
    }

    /// A service has no way to refuse in front of a person, so a transfer that is already
    /// running shows itself. Nothing else says why the choice did nothing.
    func received(fromFinder paths: [String]) {
        if !received(paths, from: .statusItem) {
            panel.open()
        }
        // A service can start the app, and then come before the status icon has its window,
        // which the panel needs. The window is there on the next turn.
        if !panel.isOpen {
            DispatchQueue.main.async { [weak self] in
                MainActor.assumeIsolated { self?.panel.open() }
            }
        }
    }

    private func route(_ items: SendItems, from source: Source) -> Bool {
        guard !flow.isActive, !items.isEmpty else { return false }
        flow.dismiss()
        pairing.cancel()
        showsSettings = false
        if let device = Self.straightOut(devices: devices, selection: selection, from: source) {
            pending = nil
            notice = nil
            flow.start(items, to: device)
        } else {
            pending = items
            notice = UIString.idleChooseDevice.text
            refresh()
        }
        panel.open()
        return true
    }

    #if DEBUG
    /// `--send-probe`, which only a debug build has: a drop on the panel, then a click on the
    /// peer's row, because a probe's peer is a stranger and the drop waits for one.
    func probeSend(_ paths: [String], to id: String) {
        if received(paths, from: .panel) {
            pick(id)
        }
    }
    #endif

    /// A row click sends what waits for a device. With nothing waiting, an unpaired device's row
    /// asks for its code, since a person who sees it show one reaches for its row first, not for
    /// Add new device. `osprey_ui::pair::Flow::choose` does the same on Windows.
    private func pick(_ id: String) {
        if pending == nil, let device = devices.first(where: { $0.id == id }),
           device.status == .visible {
            showsSettings = false
            pairing.choose(device)
            return
        }
        selection = id
        guard let items = pending, let device = devices.first(where: { $0.id == id }) else {
            refresh()
            return
        }
        pending = nil
        notice = nil
        flow.start(items, to: device)
    }

    /// The status panel closes first, because the file dialog takes the keyboard from it.
    private func chooseFile() {
        panel.close()
        pickFiles { [weak self] urls in
            self?.received(urls.map(\.path), from: .panel)
        }
    }

    private func sendClipboard() {
        guard let items = SendItems.clipboard(pasteboard) else {
            notice = UIString.idleClipboardEmpty.text
            refresh()
            return
        }
        _ = route(items, from: .panel)
    }

    /// Whichever transfer the panel has on show gets the press.
    private func cancelShown() {
        if showsReceive {
            receive.cancel()
        } else {
            flow.cancel()
        }
    }

    private func dismissShown() {
        if showsReceive, receive.hasResult {
            receive.dismiss()
        } else {
            flow.dismiss()
        }
    }

    /// A kept link can wait for days, so it gives way to what a person starts: a send and its
    /// result, or files waiting for a device. It comes back after them.
    private var showsReceive: Bool {
        receive.shown != nil && !(receive.linkKept && (flow.model != nil || pending != nil))
    }

    private func openFolder() {
        showFolder(receive.shownFolder.path)
        panel.close()
    }

    private func openLink() {
        guard let url = receive.openLink() else { return }
        openURL(url)
        if !receive.showsLink {
            panel.close()
        }
    }

    private func showSettings(_ show: Bool) {
        showsSettings = show
        renaming = nil
        settingsNotice = nil
        loginNotice = nil
        refresh()
    }

    private func pairWith(_ id: String) {
        guard let device = devices.first(where: { $0.id == id }) else { return }
        pairing.choose(device)
    }

    private func setAutoAccept(_ deviceID: String, _ on: Bool) {
        settingsNotice =
            peers?.setAutoAccept(deviceID, on) == true ? nil : UIString.settingsChangeFailed.text
        refresh()
    }

    private func setAllowControl(_ deviceID: String, _ on: Bool) {
        let worked = peers?.setAllowControl(deviceID, on) == true
        settingsNotice = worked ? nil : UIString.settingsChangeFailed.text
        if worked && on && !canPostInput() {
            askForAccess()
        }
        refresh()
    }

    /// Rename in a row: its field starts with the name on show, and only one row is renamed.
    private func startRename(_ deviceID: String) {
        guard let device = paired.first(where: { $0.deviceID == deviceID }) else { return }
        renaming = deviceID
        renameDraft = device.customName ?? device.name
        settingsNotice = nil
        refresh()
    }

    /// Enter or Save. Only spaces, or the device's own name, give the device its own name back,
    /// so a name it later gives itself shows here. A refused name keeps the field open with what
    /// was typed, and says so.
    private func saveName(_ text: String) {
        guard let deviceID = renaming else { return }
        let name = text.trimmingCharacters(in: .whitespacesAndNewlines)
        let own = paired.first(where: { $0.deviceID == deviceID })?.name
        if peers?.setName(deviceID, name.isEmpty || name == own ? nil : name) == true {
            renaming = nil
            settingsNotice = nil
        } else {
            renameDraft = text
            settingsNotice = UIString.settingsChangeFailed.text
        }
        refresh()
    }

    private func endRename() {
        renaming = nil
        refresh()
    }

    private func forget(_ deviceID: String) {
        settingsNotice =
            peers?.forget(deviceID) == true ? nil : UIString.settingsChangeFailed.text
        refresh()
    }

    /// Remove all devices. A removal that fails stops it, and the ones before it stay removed.
    private func forgetAll() {
        var worked = true
        for device in paired where peers?.forget(device.deviceID) != true {
            worked = false
            break
        }
        settingsNotice = worked ? nil : UIString.settingsChangeFailed.text
        refresh()
    }

    /// The head's theme button. `NSApp` keeps the system's appearance, since only the panel
    /// takes the choice.
    private func toggleTheme() {
        let system = PanelTheme(of: NSApp.effectiveAppearance)
        let choice = PanelTheme.flipped(system: system, choice: settings.theme)
        settings.theme = choice
        panel.theme = choice
    }

    /// The panel closes first, as for a file dialog, and comes back with the settings on show.
    private func chooseFolder() {
        panel.close()
        pickFolder { [weak self] url in
            self?.folderChosen(url)
        }
    }

    private func toggleOpenAtLogin() {
        guard let loginItem else { return }
        loginNotice = loginItem.set(loginItem.state == .off) ? nil : UIString.settingsLoginFailed.text
        refresh()
    }

    private func folderChosen(_ url: URL?) {
        if let url {
            settings.receiveFolder = url.path
            peers?.setDestination(url.path)
            receive.folder = AppPaths.receiveFolder(path: url.path)
        }
        showsSettings = true
        refresh()
        panel.open()
    }

    /// The PNG as it came: the core checked its header, and only the app that pastes decodes it.
    private func copyImage(_ png: Data) -> Bool {
        pasteboard.clearContents()
        return pasteboard.setData(png, forType: .png)
    }

    private func copy(_ text: String) -> Bool {
        pasteboard.clearContents()
        return pasteboard.setString(text, forType: .string)
    }

    /// Closing is no answer: an Ask stays until a person answers it or its 60 s run out. It ends
    /// only the result on show, so what waits behind an Ask or another result is still read, and
    /// a link stays until Close, because nothing else can open it.
    private func panelClosed() {
        pending = nil
        notice = nil
        // A code must not stay usable with nothing on show, and the panel opens on the devices.
        pairing.cancel()
        showsSettings = false
        renaming = nil
        if !showsReceive {
            flow.dismiss()
        } else if receive.asks.isEmpty {
            receive.panelClosed()
        }
        // Nothing above has to change, and the next opening must not show the settings again.
        refresh()
        updateNotifications()
    }

    /// One ring on the icon. A send wins, because a person started it here.
    private func updateRing() {
        panel.setRing(flow.model?.ring ?? receive.ring)
    }

    private func flowChanged() {
        updateRing()
        refresh()
        // A sent result can wait for the next opening. These need a person's attention.
        switch flow.model?.phase {
        case .failed, .stopped: panel.open(takingKeys: false)
        default: break
        }
    }

    private func receiveChanged(_ change: ReceiveFlow.Change) {
        updateRing()
        refresh()
        switch change {
        case .attention:
            // Whatever the person is typing must not land on Accept.
            panel.open(takingKeys: false)
        case .gone:
            // It opened for this, so it goes with it, unless something else is on show.
            if receive.shown == nil, flow.model == nil, pending == nil, pairing.phase == nil,
                !showsSettings
            {
                panel.close()
            }
        case .quiet:
            break
        }
        updateNotifications()
    }

    /// The panel cannot be seen over a locked screen, but it still counts as open there.
    func followScreenLock() {
        for name in ["com.apple.screenIsLocked", "com.apple.screenIsUnlocked"] {
            DistributedNotificationCenter.default().addObserver(
                forName: Notification.Name(name), object: nil, queue: .main
            ) { [weak self] _ in
                MainActor.assumeIsolated { self?.updateNotifications() }
            }
        }
    }

    /// A notification stands in for the panel, so there is one for each Ask while nobody can see
    /// the panel.
    private func updateNotifications() {
        let wanted = panel.isOpen && !screenIsLocked() ? [] : receive.asks
        let ids = Set(wanted.map(\.id))
        for id in notified.subtracting(ids) {
            notifier?.remove(id)
        }
        for ask in wanted where !notified.contains(ask.id) {
            notifier?.post(ask)
        }
        notified = ids
    }

    /// An Ask or a receive beats a send, which runs on behind it with its ring.
    /// Control or Accessibility changed, which only the settings view shows.
    func refreshSettings() {
        if showsSettings {
            refresh()
        }
    }

    private func refresh() {
        let behind = receive.linkKept && !showsReceive
        if linkBehind, !behind {
            receive.linkReturned()
        }
        linkBehind = behind
        if showsReceive, let shown = receive.shown {
            panel.update(shown)
        } else if let model = flow.model {
            panel.update(.send(model))
        } else if let phase = pairing.phase {
            panel.update(.pair(PairModel(phase: phase, nearby: devices)))
        } else if showsSettings {
            // Read each time, because a person can change it in System Settings.
            let openAtLogin = loginItem?.state
            let approval = openAtLogin == .needsApproval ? UIString.settingsLoginNeedsApproval.text : nil
            let needsAccess = paired.contains(where: \.allowControl) && !canPostInput()
            panel.update(
                .settings(
                    SettingsModel(
                        devices: paired,
                        folder: receive.folder.name,
                        notice: settingsNotice,
                        openAtLogin: openAtLogin,
                        loginNotice: loginNotice ?? approval,
                        accessNotice: needsAccess ? UIString.settingsControlNeedsAccess.text : nil,
                        renaming: renaming)))
        } else {
            panel.update(
                .idle(
                    IdleModel(
                        devices: devices,
                        visibleToEveryone: visibility.isOn,
                        selection: devices.count > 1 ? target?.id : nil,
                        notice: notice ?? (notStarted ? UIString.idleNotStarted.text : nil))))
        }
    }
}

/// Whether the session's screen is locked.
enum ScreenLock {
    static var isLocked: Bool {
        let session = CGSessionCopyCurrentDictionary() as? [String: Any]
        return session?["CGSSessionScreenIsLocked"] as? Bool ?? false
    }
}

enum FilePicker {
    static func makePanel() -> NSOpenPanel {
        let panel = NSOpenPanel()
        panel.canChooseFiles = true
        panel.canChooseDirectories = true
        panel.allowsMultipleSelection = true
        return panel
    }

    static func choose(_ done: @escaping ([URL]) -> Void) {
        let panel = makePanel()
        present(panel) { done($0 == .OK ? panel.urls : []) }
    }

    static func chooseFolder(_ done: @escaping (URL?) -> Void) {
        let panel = NSOpenPanel()
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.canCreateDirectories = true
        panel.allowsMultipleSelection = false
        present(panel) { done($0 == .OK ? panel.url : nil) }
    }

    /// An accessory app is not active, and a dialog that opens behind other windows is lost, so
    /// the app activates first. `NSApp.deactivate()` afterwards left this app frontmost with no
    /// window, so typing went nowhere: the app that was in front gets the activation back.
    ///
    /// `done` waits for that hand-back. It usually opens the panel, and an activation landing
    /// after that takes the panel's key status, which closes it and drops what was chosen.
    private static func present(
        _ panel: NSOpenPanel, _ done: @escaping (NSApplication.ModalResponse) -> Void
    ) {
        let before = NSWorkspace.shared.frontmostApplication
        NSApp.activate()
        panel.begin { response in
            handBack(to: before) { done(response) }
        }
    }

    /// Runs `next` once this app has resigned active, or after `handBackLimit` if the system
    /// refuses the activation, so a refusal never loses the choice.
    private static func handBack(to app: NSRunningApplication?, then next: @escaping () -> Void) {
        guard let app, NSApp.isActive,
            returnsTo(
                app.processIdentifier, terminated: app.isTerminated,
                own: ProcessInfo.processInfo.processIdentifier)
        else {
            NSApp.deactivate()
            next()
            return
        }
        let once = Once(next)
        once.observer = NotificationCenter.default.addObserver(
            forName: NSApplication.didResignActiveNotification, object: NSApp, queue: .main
        ) { _ in
            MainActor.assumeIsolated { once.run() }
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + handBackLimit) {
            MainActor.assumeIsolated { once.run() }
        }
        NSApp.yieldActivation(to: app)
        app.activate(options: [])
    }

    static let handBackLimit: TimeInterval = 0.5

    /// One run of a hand-back's continuation, whichever of its two triggers comes first.
    final class Once {
        private var next: (() -> Void)?
        var observer: NSObjectProtocol?

        init(_ next: @escaping () -> Void) { self.next = next }

        func run() {
            if let observer {
                NotificationCenter.default.removeObserver(observer)
                self.observer = nil
            }
            guard let next else { return }
            self.next = nil
            next()
        }
    }

    /// Whether the keyboard goes back to the app that was in front before a dialog: not to this
    /// app, which was in front already, and not to one that has quit since.
    static func returnsTo(_ pid: pid_t, terminated: Bool, own: pid_t) -> Bool {
        !terminated && pid != own
    }
}
