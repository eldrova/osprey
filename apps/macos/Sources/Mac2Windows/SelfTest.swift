import AppKit
import CM2W

/// `--self-test`: drives the real status item and panel of this process and prints each check.
/// It exits 0 when all ran and passed, 1 on a failure, and 3 when a check could not run.
///
/// Presses go through the button, as a click does. A click in another app needs real input
/// events, so that case is not covered here. On a locked screen the menu bar does not place the
/// item and no window gets the keyboard, so the checks that need either are skipped.
struct SelfTest {
    let controller: PanelController
    let coordinator: SendCoordinator

    func run() -> Int32 {
        var failed = false
        var skipped = false
        func check(_ name: String, _ result: Bool) {
            print("\(result ? "ok  " : "FAIL") \(name)")
            failed = failed || !result
        }
        func skip(_ name: String) {
            print("skip \(name)")
            skipped = true
        }

        // A null context is refused before anything starts, so this proves the link only.
        check("core is linked", m2w_stop(nil) == M2W_ERR_ARGUMENT)
        let info = Bundle.main.infoDictionary ?? [:]
        check("runs from the bundle", info["LSUIElement"] as? Bool == true)
        check("stays out of the Dock", NSApp.activationPolicy() == .accessory)
        check("strings come from the bundle", StringTable.bundle == .main)
        for language in StringTable.languages {
            check(
                "every string is in \(language)",
                StringTable.missingKeys(in: .main, language: language).isEmpty)
        }
        check("status item has a button", controller.statusItem.button?.window != nil)
        check(
            "status menu holds Quit",
            controller.statusMenu.items.filter { !$0.isHidden }.map(\.action)
                == [#selector(NSApplication.terminate(_:))])

        // The menu bar places a new item a moment after it is created.
        let deadline = Date(timeIntervalSinceNow: 5)
        while (controller.iconFrame?.minY ?? 0) <= 0, Date() < deadline {
            settle()
        }
        guard let button = controller.statusItem.button, let icon = controller.iconFrame else {
            check("icon has a frame", false)
            return 1
        }
        print("icon \(icon)")
        check("icon is on a screen", icon.minY > 0)

        let locked = ScreenLock.isLocked
        if locked {
            print("the screen is locked")
        }

        check("starts closed", !controller.isOpen)
        // The first opening, which pays for the window.
        timeOpen("panel draws in under 100 ms", locked: locked, check: check, skip: skip)
        settle()
        check("click opens", controller.isOpen)
        check("panel is nonactivating", controller.panel.styleMask.contains(.nonactivatingPanel))
        check("icon is highlighted", button.isHighlighted)

        let frame = controller.panel.frame
        print("panel \(frame)")
        check("panel has its width", frame.width == Metrics.panelWidth)
        check("panel has height", frame.height > 200)
        check("panel is below the icon", frame.maxY <= icon.minY)
        check("panel spans the icon", frame.minX <= icon.midX && icon.midX <= frame.maxX)
        if let visible = button.window?.screen?.visibleFrame {
            // A window lands on whole points, and the icon can sit on half of one.
            let top = min(icon.minY, visible.maxY) - PanelPlacement.gap
            check("panel hangs 6 points below the bar", abs(frame.maxY - top) <= 0.5)
            check("panel is on screen", visible.contains(frame))
        }

        button.performClick(nil)
        check("second click closes", !controller.isOpen)
        check("highlight is gone", !button.isHighlighted)

        button.performClick(nil)
        controller.panel.cancelOperation(nil)
        check("Esc closes", !controller.isOpen)

        button.performClick(nil)
        controller.windowDidResignKey(Notification(name: NSWindow.didResignKeyNotification))
        check("the resign handler closes", !controller.isOpen)

        if locked {
            skip("panel takes keys")
            skip("losing the keyboard closes")
        } else {
            button.performClick(nil)
            settle()
            check("panel takes keys", controller.panel.isKeyWindow)
            // Another window taking the keyboard is what a click elsewhere does to the panel.
            let other = StatusPanel()
            other.setFrame(NSRect(x: 0, y: 0, width: 40, height: 40), display: false)
            other.makeKeyAndOrderFront(nil)
            settle()
            check("losing the keyboard closes", !controller.isOpen)
            other.orderOut(nil)
        }

        controller.close()
        checkContent(button: button, check: check)

        controller.close()
        controller.update(.idle(.crowded))
        timeOpen("a full list draws in under 100 ms", locked: locked, check: check, skip: skip)
        controller.close()
        controller.update(.idle(.empty))
        checkSending(check: check)
        checkReceiving(check: check)
        checkPairing(locked: locked, check: check)
        checkFinderService(check: check)
        checkLoginItem(check: check)

        if failed {
            return 1
        }
        return skipped ? 3 : 0
    }

    /// The material, a live update and Reduce Transparency, on the real panel. The
    /// setting comes from `accessibility`, so no system setting changes.
    private func checkContent(button: NSStatusBarButton, check: (String, Bool) -> Void) {
        check("the panel is the material", controller.panel.contentView === controller.surface)
        check("no system animation", controller.panel.animationBehavior == .none)
        controller.update(.idle(.sample))
        button.performClick(nil)
        settle()

        let one = controller.panel.frame
        check("the content fills the panel", controller.content?.frame.size == one.size)
        controller.update(.idle(.crowded))
        let full = controller.panel.frame
        check("a new device grows the open panel", full.height > one.height)
        check("its top stays", full.maxY == one.maxY)
        check("the content follows", controller.content?.frame.size == full.size)
        check("a long list stays on screen", full.height < 600)
        controller.update(.idle(.sample))

        check("the material shows by default", controller.content?.solid == false)
        controller.accessibility = { PanelAccessibility(reduceTransparency: true) }
        controller.refresh()
        check("Reduce Transparency paints the panel", controller.content?.solid == true)
        controller.accessibility = { PanelAccessibility(reduceTransparency: false) }
        controller.refresh()
        check("turning it off shows the material", controller.content?.solid == false)
        controller.accessibility = { .current }
    }

    /// The whole send path on the real panel and status item, with a stand-in for the core.
    /// Drops come in through the same calls a drag ends in, and AppKit delivering a real drag
    /// needs a person. Presses go through each control's own action.
    private func checkSending(check: (String, Bool) -> Void) {
        let core = StandInCore()
        coordinator.flow.core = core
        let window = controller.statusItem.button?.window
        check("the icon's window asks the drop target", window?.delegate === controller.statusDrop)

        let paths = [Bundle.main.executablePath ?? "/bin/ls"]
        let one = Device(id: "a", name: "One", kind: .desktop, status: .paired)
        let two = Device(id: "b", name: "Two", kind: .laptop, status: .paired)

        coordinator.devices = [Device(id: "s", name: "Stranger", kind: .desktop, status: .visible)]
        check("a drop for a lone stranger is taken", controller.statusDrop.onDrop(paths))
        check("and waits for a click", core.requests.isEmpty && controller.isOpen)
        controller.close()

        coordinator.devices = [one]
        check("a drop on the icon is taken", controller.statusDrop.onDrop(paths))
        wait { core.requests.count == 1 }
        check("one device: the drop goes to it", core.requests.first?.host == "a.local.")
        check("the request carries the proven id", core.requests.first?.deviceID == "id-a")
        check("the request carries the path", core.requests.first?.paths == paths)
        check("the panel opens for the send", controller.isOpen)
        check("waiting shows", controller.content is TransferView)
        check("the ring shows while waiting", controller.ringPercent == 0)
        check("a drop during a transfer is refused", !controller.statusDrop.canDrop())

        let progress = TransferProgress(
            id: 1, bytesDone: 50, bytesTotal: 100, currentName: "a.jpg", secondsLeft: 3)
        let waiting = controller.content
        coordinator.flow.handle(.progress(progress))
        let moving = controller.content
        check("progress replaces waiting", moving !== waiting)
        check("the ring follows progress", controller.ringPercent == 50)
        coordinator.flow.handle(
            .progress(
                TransferProgress(
                    id: 1, bytesDone: 75, bytesTotal: 100, currentName: "a.jpg", secondsLeft: 2)))
        check("more progress keeps the view and its Cancel", controller.content === moving)
        check("the ring moves on", controller.ringPercent == 75)
        coordinator.flow.handle(.ended(TransferEnd(id: 1, direction: "send", state: "done")))
        check("the ring is gone", controller.ringPercent == nil)
        guard case .sent = coordinator.flow.model?.phase else {
            check("sent shows", false)
            return
        }
        press(check: check)
        check("Close leaves the result", coordinator.flow.model == nil)
        check("idle comes back", controller.content is IdleView)

        coordinator.devices = [one, two]
        check("several devices: the drop waits", controller.statusDrop.onDrop(paths))
        settle()
        check("nothing went out", core.requests.count == 1)
        check("the panel stays open to choose", controller.isOpen)
        rows.last?.onPress?()
        wait { core.requests.count == 2 }
        check("a click on a row sends", core.requests.last?.host == "b.local.")
        coordinator.flow.handle(
            .ended(TransferEnd(id: 2, direction: "send", state: "failed", reason: "tls")))
        guard case .failed(_, canRetry: true) = coordinator.flow.model?.phase else {
            check("failed shows", false)
            return
        }
        press(primary: true, check: check)
        wait { core.requests.count == 3 }
        check("Try Again sends again", core.requests.last?.host == "b.local.")
        press(check: check)
        check("Cancel reaches the core", core.cancelled == [3])
        coordinator.flow.handle(
            .ended(TransferEnd(id: 3, direction: "send", state: "cancelled", reason: "user")))
        check("a cancelled send leaves no result", coordinator.flow.model == nil)
        check("the ring is gone after a cancel", controller.ringPercent == nil)

        controller.open()
        rows.first?.onPress?()
        check("a click with nothing waiting sends nothing", core.requests.count == 3)
        check("the icon still asks with a selection", controller.statusDrop.onDrop(paths))
        settle()
        check("so nothing went out", core.requests.count == 3)
        controller.close()
        controller.open()
        rows.first?.onPress?()
        settle()
        check("closing the panel drops what waited", core.requests.count == 3)
        check("a drop in the panel is taken", coordinator.received(paths, from: .panel))
        wait { core.requests.count == 4 }
        check("it goes to the selection", core.requests.last?.host == "a.local.")
        controller.close()
        check("the panel is closed for the next check", !controller.isOpen)
        coordinator.flow.handle(.ended(TransferEnd(id: 4, direction: "send", state: "declined")))
        guard case .stopped = coordinator.flow.model?.phase else {
            check("declined shows", false)
            return
        }
        check("a decline opens the panel by itself", controller.isOpen)
        check("and leaves the keyboard where it was", !controller.panel.isKeyWindow)
        controller.close()
        check("closing leaves the result", coordinator.flow.model == nil)

        let empty = NSPasteboard.withUniqueName()
        empty.clearContents()
        coordinator.pasteboard = empty
        controller.open()
        idleButton(title: UIString.idleSendClipboard.text)?.onPress?()
        settle()
        check("an empty clipboard sends nothing", core.requests.count == 4)
        empty.setString("hello", forType: .string)
        idleButton(title: UIString.idleSendClipboard.text)?.onPress?()
        wait { core.requests.count == 5 }
        check("Send Clipboard sends its text", core.requests.last?.texts == ["hello"])
        coordinator.flow.handle(.ended(TransferEnd(id: 5, direction: "send", state: "done")))
        controller.close()
        empty.releaseGlobally()

        var picked = false
        coordinator.pickFiles = { done in
            picked = true
            done([URL(fileURLWithPath: paths[0])])
        }
        controller.open()
        idleButton(title: UIString.idleChooseFile.text)?.onPress?()
        wait { core.requests.count == 6 }
        check("Choose File goes through the picker", picked)
        check("what it chose is sent", core.requests.last?.paths == paths)
        coordinator.flow.handle(.ended(TransferEnd(id: 6, direction: "send", state: "done")))
        controller.close()

        // A stranger can take the name and model of the real device while that one sleeps.
        let strangers = StandInCore()
        coordinator.flow.core = strangers
        coordinator.devices = [Device(id: "s", name: "Stranger", kind: .desktop, status: .visible)]
        check("a panel drop for a lone stranger is taken", coordinator.received(paths, from: .panel))
        settle()
        check("and waits for a click", strangers.requests.isEmpty && controller.isOpen)
        controller.close()
        let board = NSPasteboard.withUniqueName()
        board.clearContents()
        board.setString("hello", forType: .string)
        coordinator.pasteboard = board
        controller.open()
        idleButton(title: UIString.idleSendClipboard.text)?.onPress?()
        settle()
        check("Send Clipboard for a lone stranger waits too", strangers.requests.isEmpty)
        controller.close()
        board.releaseGlobally()
        coordinator.devices = []
        coordinator.flow.core = nil
    }

    /// The whole receive path on the real panel and status item, with a stand-in for the core,
    /// the notifications and Finder. The real notifier is built, so a crash there shows, but it
    /// posts nothing and never asks for permission.
    private func checkReceiving(check: (String, Bool) -> Void) {
        let core = StandInCore()
        let notes = StandInNotifier()
        var shown: [String] = []
        var opened: [URL] = []
        // Each check below chooses an open or a closed panel, which a locked screen would hide.
        coordinator.screenIsLocked = { false }
        let realClipboard = NSPasteboard.general.changeCount
        let clipboard = NSPasteboard.withUniqueName()
        coordinator.pasteboard = clipboard
        coordinator.openURL = { opened.append($0) }
        let receive = coordinator.receive
        receive.core = core
        receive.folder = ReceiveFolder(path: "/tmp/received")
        var clock: TimeInterval = 0
        receive.now = { clock }
        coordinator.notifier = notes
        coordinator.showFolder = { shown.append($0) }

        func ask(_ id: UInt64) {
            coordinator.handle(
                CoreEvent(
                    json: """
                        {"event":"ask","id":\(id),"device_id":"d","sender_name":"Peer",\
                        "trust":"paired","total_size":5,\
                        "items":[{"id":"1","kind":"file","path":"a.pdf","size":5}]}
                        """))
        }
        func end(
            _ id: UInt64, _ state: String, reason: String? = nil, files: [String]? = nil,
            texts: [String]? = nil, urls: [String]? = nil
        ) {
            coordinator.handle(
                .ended(
                    TransferEnd(
                        id: id, direction: "receive", state: state, reason: reason, files: files,
                        texts: texts, urls: urls)))
        }
        func button(_ title: String) -> ActionButton? {
            controls(in: controller.content).compactMap { $0 as? ActionButton }.first {
                $0.accessibilityLabel() == title
            }
        }

        check("nothing is open before an Ask", !controller.isOpen)
        ask(1)
        check("an Ask opens the panel", controller.isOpen)
        check("Incoming shows", controller.content is IncomingView)
        check("and takes no keyboard", !controller.panel.isKeyWindow)
        check("no notification with the panel open", notes.posted.isEmpty)
        check("Accept shows", button(UIString.incomingAccept.text) != nil)
        check("Decline shows", button(UIString.incomingDecline.text) != nil)

        controller.close()
        check("closing is no answer", core.answers.isEmpty && receive.asks.count == 1)
        check("a closed panel posts the Ask", notes.posted == [1])
        controller.open()
        check("a reopened panel shows the Ask", controller.content is IncomingView)
        check("and takes the notification away", notes.removed == [1])
        button(UIString.incomingAccept.text)?.onPress?()
        check("a press too soon after an Ask does nothing", core.answers.isEmpty)
        clock += ReceiveFlow.readingTime
        button(UIString.incomingAccept.text)?.onPress?()
        check("Accept reaches the core", core.answers.last?.id == 1 && core.answers.last?.accept == true)
        check("receiving shows", controller.content is TransferView)
        check("the ring shows while receiving", controller.ringPercent == 0)
        check("Open Folder waits for the end", button(UIString.doneOpenFolder.text) == nil)
        end(1, "done", files: ["/tmp/received/a.pdf"])
        check("the ring is gone at the end", controller.ringPercent == nil)
        button(UIString.doneOpenFolder.text)?.onPress?()
        check("Open Folder shows the folder", shown == ["/tmp/received"])
        check("and closes the panel", !controller.isOpen)

        ask(2)
        clock += ReceiveFlow.readingTime
        button(UIString.incomingDecline.text)?.onPress?()
        check("Decline reaches the core", core.answers.last?.id == 2 && core.answers.last?.accept == false)
        check("Decline closes the panel it opened", !controller.isOpen)
        end(2, "declined")
        check("its ending opens nothing", !controller.isOpen)

        ask(3)
        controller.close()
        check("a second Ask is posted too", notes.posted == [1, 3])
        end(3, "timed_out")
        check("an Ask that runs out is withdrawn", notes.removed.last == 3)
        check("and leaves nothing", receive.shown == nil && !controller.isOpen)

        ask(4)
        controller.close()
        notes.onAnswer?(4, true)
        check("a notification's Accept reaches the core", core.answers.last?.id == 4)
        check("the panel stays closed for it", !controller.isOpen)
        end(4, "failed", reason: "receive")
        check("a failed receive opens the panel", controller.isOpen)
        check("with no way to try again", button(UIString.failedRetry.text) == nil)
        check("and leaves the keyboard alone", !controller.panel.isKeyWindow)
        controller.close()
        check("closing leaves the result", receive.shown == nil)

        end(99, "failed", reason: "insufficient_storage")
        check("an Ask nobody saw shows nothing", !controller.isOpen && receive.shown == nil)

        ask(5)
        clock += ReceiveFlow.readingTime
        button(UIString.incomingAccept.text)?.onPress?()
        button(UIString.transferCancel.text)?.onPress?()
        check("Cancel reaches the core", core.cancelled == [5])
        end(5, "cancelled", reason: "user")
        check("a cancel leaves no result", receive.shown == nil)
        controller.close()

        ask(6)
        clock += ReceiveFlow.readingTime
        button(UIString.incomingAccept.text)?.onPress?()
        end(
            6, "done", texts: ["hello"],
            urls: ["https://one.example/", "https://two.example/"])
        check("accepted text reaches the clipboard", clipboard.string(forType: .string) == "hello")
        check("no link opens by itself", opened.isEmpty)
        button(UIString.doneOpenLink.text)?.onPress?()
        check("a press under the cursor at the end opens nothing", opened.isEmpty)
        clock += ReceiveFlow.readingTime
        button(UIString.doneOpenLink.text)?.onPress?()
        check("Open opens the link on show", opened.map(\.host) == ["one.example"])
        check("the next link stays on show", controller.isOpen)
        controller.close()
        check("closing keeps a link nobody opened", receive.showsLink)
        controller.open()
        clock += ReceiveFlow.readingTime
        button(UIString.doneOpenLink.text)?.onPress?()
        check("the last link opens too", opened.map(\.host) == ["one.example", "two.example"])
        check("and that closes the panel", !controller.isOpen)
        check("and leaves no result", receive.shown == nil)

        // A link kept through a close gives way to what a person starts.
        receive.core = core
        coordinator.flow.core = core
        coordinator.devices = [Device(id: "a", name: "A", kind: .desktop, status: .paired)]
        ask(7)
        clock += ReceiveFlow.readingTime
        button(UIString.incomingAccept.text)?.onPress?()
        end(7, "done", urls: ["https://three.example/"])
        controller.close()
        check("the kept link stays", receive.linkKept)
        let sends = core.requests.count
        check("a drop goes out past a kept link", controller.statusDrop.onDrop(["/etc/hosts"]))
        wait { core.requests.count == sends + 1 }
        check("the send shows, not the link", button(UIString.transferCancel.text) != nil)
        button(UIString.transferCancel.text)?.onPress?()
        check("its Cancel reaches the send", core.cancelled.last == UInt64(sends + 1))
        coordinator.flow.handle(
            .ended(
                TransferEnd(
                    id: UInt64(sends + 1), direction: "send", state: "failed", reason: "connection")))
        check("a failed send shows its reason", button(UIString.failedRetry.text) != nil)
        check("with the link behind it", receive.linkKept && button(UIString.doneOpenLink.text) == nil)
        clock += ReceiveFlow.readingTime
        button(UIString.doneClose.text)?.onPress?()
        check("Close comes back to the link", button(UIString.doneOpenLink.text) != nil)
        button(UIString.doneOpenLink.text)?.onPress?()
        check("a second click on that Close opens nothing", opened.count == 2)
        clock += ReceiveFlow.readingTime
        button(UIString.doneOpenLink.text)?.onPress?()
        check("the kept link opens after its wait", opened.last?.host == "three.example")
        check("and nothing is left", receive.shown == nil && coordinator.flow.model == nil)
        controller.close()
        coordinator.devices = []
        coordinator.flow.core = nil

        check("the real clipboard was left alone", NSPasteboard.general.changeCount == realClipboard)
        clipboard.releaseGlobally()

        coordinator.notifier = nil
        receive.core = nil
        checkRealNotifier(check: check)
    }

    /// Reads back from the system, so a process with no permission can run it: nothing is posted.
    private func checkRealNotifier(check: (String, Bool) -> Void) {
        guard let real = UserNotifier.make() else {
            check("the bundle can reach notifications", false)
            return
        }
        let box = CategoryBox()
        real.registeredCategories { box.names = $0 }
        wait { box.names != nil }
        check("the Accept and Decline category is registered", box.names?.contains(AskResponse.category) == true)
    }

    private var rows: [DeviceRow] {
        controls(in: controller.content).compactMap { $0 as? DeviceRow }.filter(\.isDevice)
    }

    private func idleButton(title: String) -> ActionButton? {
        controls(in: controller.content).compactMap { $0 as? ActionButton }.first {
            $0.accessibilityLabel() == title
        }
    }

    /// The Finder's menu, called the way the system calls it, on a private pasteboard.
    private func checkFinderService(check: (String, Bool) -> Void) {
        let core = StandInCore()
        coordinator.flow.core = core
        let service = FinderService { coordinator.received(fromFinder: $0) }
        let pasteboard = NSPasteboard(name: NSPasteboard.Name("com.eldrova.mac2windows.selftest"))
        defer { pasteboard.releaseGlobally() }
        pasteboard.clearContents()
        let paths = [Bundle.main.executablePath ?? "/bin/ls", "/bin/ls"]
        pasteboard.writeObjects(paths.map { URL(fileURLWithPath: $0) as NSURL })
        func choose() {
            service.sendFiles(pasteboard, userData: nil, error: nil)
        }
        let entry = (Bundle.main.infoDictionary?["NSServices"] as? [[String: Any]])?.first
        let message = (entry?["NSMessage"] as? String ?? "") + ":userData:error:"
        check("Info.plist names the service's method", service.responds(to: Selector(message)))

        controller.close()
        coordinator.devices = [Device(id: "s", name: "Stranger", kind: .desktop, status: .visible)]
        choose()
        check("the service waits for a click on a lone stranger", core.requests.isEmpty)
        check("and opens the panel to ask", controller.isOpen && controller.content is IdleView)
        controls(in: controller.content).compactMap { $0 as? DeviceRow }.first?.onPress?()
        wait { core.requests.count == 1 }
        check("the click sends all of the selection", core.requests.first?.paths == paths)
        coordinator.flow.handle(.ended(TransferEnd(id: 1, direction: "send", state: "done")))
        controller.close()

        coordinator.devices = [Device(id: "a", name: "One", kind: .desktop, status: .paired)]
        choose()
        wait { core.requests.count == 2 }
        check("the service goes straight to a lone paired device", core.requests.last?.host == "a.local.")
        controller.close()
        choose()
        check("a second one is refused while the first runs", core.requests.count == 2)
        check("and the panel shows why", controller.isOpen && controller.content is TransferView)
        coordinator.flow.handle(.ended(TransferEnd(id: 2, direction: "send", state: "done")))
        controller.close()
        coordinator.devices = []
    }

    /// Only a stand-in is pressed, because a real press adds a login item to this Mac. The real
    /// one is read, which changes nothing.
    private func checkLoginItem(check: (String, Bool) -> Void) {
        print("login item reads \(SystemLoginItem().state)")
        let login = StandInLoginItem()
        coordinator.loginItem = login
        defer { coordinator.loginItem = nil }
        func footer() -> PanelSwitch? {
            controls(in: controller.content).compactMap { $0 as? PanelFooter }.first?.subviews
                .compactMap { $0 as? PanelSwitch }.first
        }
        func isOn() -> Bool { footer()?.accessibilityValue() as? Int == 1 }
        func notice() -> String? { (controller.content as? SettingsView)?.model.loginNotice }
        func openSettings() {
            controller.close()
            controller.open()
            check("an opening starts on the devices", controller.content is IdleView)
            controls(in: controller.content).compactMap { $0 as? IconButton }.first?.onPress?()
        }

        openSettings()
        check("the settings show the login switch", footer() != nil && !isOn())
        check("a press reads as one", footer()?.accessibilityPerformPress() == true)
        check("the press registers", login.changes == [true] && isOn())
        footer()?.onPress?()
        check("the next press unregisters", login.changes == [true, false] && !isOn())
        login.refuses = true
        footer()?.onPress?()
        check("a refused change keeps the switch", login.changes.count == 3 && !isOn())
        check("and says so", notice() == UIString.settingsLoginFailed.text)
        login.refuses = false
        login.state = .needsApproval
        openSettings()
        check("a wait for approval reads as on", isOn())
        check("and tells where to allow it", notice() == UIString.settingsLoginNeedsApproval.text)
        footer()?.onPress?()
        check("a press withdraws it", login.changes.last == false && !isOn())
        check("and the line goes", notice() == nil)
        controller.close()
    }

    private func controls(in view: NSView?) -> [NSView] {
        (view?.subviews ?? []).flatMap { [$0] + controls(in: $0) }
    }

    /// The pairing, visibility and settings paths on the real panel, with a stand-in for the core.
    /// A person typing into the code entry needs the keyboard, so this calls what a key ends in.
    private func checkPairing(locked: Bool, check: (String, Bool) -> Void) {
        let core = StandInCore()
        let defaults = UserDefaults(suiteName: "com.eldrova.mac2windows.selftest")
        defer { defaults?.removePersistentDomain(forName: "com.eldrova.mac2windows.selftest") }
        coordinator.settings = AppSettings(defaults: defaults ?? .standard)
        coordinator.pairing.core = core
        coordinator.visibility.core = core
        coordinator.peers = core
        coordinator.flow.core = core
        coordinator.receive.core = core
        coordinator.devices = []
        controller.close()
        controller.open()
        check("the panel opens on the devices", controller.content is IdleView)

        func switches() -> [PanelSwitch] {
            controls(in: controller.content).compactMap { $0 as? PanelSwitch }
        }
        func isOn(_ control: PanelSwitch?) -> Bool { control?.accessibilityValue() as? Int == 1 }

        var expire: (() -> Void)?
        var lifetime: TimeInterval?
        coordinator.visibility.schedule = { delay, work in
            lifetime = delay
            expire = work
            return {}
        }
        check("the switch can be pressed", switches().first?.onPress != nil)
        check("a press reads as one", switches().first?.accessibilityPerformPress() == true)
        check("the switch turns visible on", core.visible == [true] && isOn(switches().first))
        check("for ten minutes", lifetime == 600)
        expire?()
        check("the timer turns all of it off", core.visible == [true, false] && !isOn(switches().first))
        check("the panel stays where it was", controller.content is IdleView)

        let gear = controls(in: controller.content).compactMap { $0 as? IconButton }.first
        gear?.onPress?()
        check("the gear opens the settings", controller.content is SettingsView)
        let paired = PairedDevice(
            deviceID: String(repeating: "a", count: 64), name: "PC", os: "windows", autoAccept: false)
        coordinator.paired = [paired]
        switches().first?.onPress?()
        check("the switch sets auto-accept", core.autoAccept.first?.on == true)
        check("for that device", core.autoAccept.first?.id == paired.deviceID)
        // A PC's row has a second switch, below the rows, for keyboard and mouse control.
        switches().dropFirst().first?.onPress?()
        check("the control switch lets that PC in", core.allowControl.first?.on == true)
        check("for that device too", core.allowControl.first?.id == paired.deviceID)
        // Rename, which only this Mac shows. Rename sits just before Remove.
        func renameButton() -> IconButton? {
            controls(in: controller.content).compactMap { $0 as? IconButton }.dropLast().last
        }
        func renameField() -> NSTextField? {
            (controller.content as? SettingsView)?.keyTarget as? NSTextField
        }
        func command(_ selector: Selector) {
            guard let field = renameField() else { return }
            _ = (field.delegate as? PairedRow)?.control(field, textView: NSTextView(), doCommandBy: selector)
        }
        func type(_ text: String) {
            renameField()?.stringValue = text
            (renameField()?.delegate as? PairedRow)?.controlTextDidChange(
                Notification(name: NSControl.textDidChangeNotification))
        }
        renameButton()?.onPress?()
        check("Rename opens a field with the name on show", renameField()?.stringValue == "PC")
        if locked {
            print("skip the rename field has the keyboard")
        } else {
            check("the rename field has the keyboard", renameField()?.currentEditor() != nil)
        }
        type("Office")
        coordinator.paired = [paired, PairedDevice(
            deviceID: String(repeating: "b", count: 64), name: "Mac", os: "macos", autoAccept: false)]
        check("a list change keeps what was typed", renameField()?.stringValue == "Office")
        coordinator.paired = [paired]
        command(#selector(NSResponder.insertNewline(_:)))
        check("Enter saves the name", core.names.last?.id == paired.deviceID && core.names.last?.name == "Office")
        check("and closes the field", renameField() == nil && controller.content is SettingsView)
        renameButton()?.onPress?()
        type("Other")
        command(#selector(NSResponder.cancelOperation(_:)))
        check("Escape saves nothing", core.names.count == 1 && renameField() == nil)
        check("and leaves the panel open", controller.isOpen)
        renameButton()?.onPress?()
        type("   ")
        renameButton()?.onPress?()
        check("Save with only spaces gives the own name back", core.names.last?.name == .some(nil))

        let remove = controls(in: controller.content).compactMap { $0 as? IconButton }.last
        remove?.onPress?()
        check("Remove forgets that device", core.forgotten == [paired.deviceID])
        coordinator.paired = []

        var picked: ((URL?) -> Void)?
        coordinator.pickFolder = { picked = $0 }
        let change = controls(in: controller.content).compactMap { $0 as? ActionButton }.last
        change?.onPress?()
        check("Change gives the dialog room", !controller.isOpen && picked != nil)
        picked?(URL(fileURLWithPath: "/tmp/Inbox"))
        check("a chosen folder is kept", coordinator.settings.receiveFolder == "/tmp/Inbox")
        check("the core hears of it", core.destinations == ["/tmp/Inbox"])
        check("the next Ask goes there", coordinator.receive.folder.name == "Inbox")
        check("the settings come back", controller.isOpen && controller.content is SettingsView)
        let back = controls(in: controller.content).compactMap { $0 as? IconButton }.first
        back?.onPress?()
        check("Back leaves the settings", controller.content is IdleView)

        var addRow: DeviceRow? {
            controls(in: controller.content).compactMap { $0 as? DeviceRow }.last
        }
        var pairView: PairView? { controller.content as? PairView }
        coordinator.pairing.schedule = { _, _ in {} }
        addRow?.onPress?()
        check("Add Device shows a code", pairView?.model.phase == .code("654321"))
        check("the code brings visible mode on", core.visible.last == true)
        controller.close()
        check("a close withdraws the code", core.hidden == 1)
        check("and ends the visible mode it started", core.visible.last == false)
        controller.open()
        check("the next opening starts over", controller.content is IdleView)

        // A person who sees the other device show a code reaches for its row in the idle view.
        coordinator.devices = [Device(id: "s", name: "Stranger", kind: .desktop, status: .visible)]
        controls(in: controller.content).compactMap { $0 as? DeviceRow }.first?.onPress?()
        check("an unpaired row in the idle view asks for its code", pairView?.keyTarget is CodeEntry)
        check("and withdraws no code, since none showed", core.hidden == 1)
        controller.close()
        check("a close leaves that entry", coordinator.pairing.phase == nil)
        coordinator.devices = []
        controller.open()

        addRow?.onPress?()
        let stranger = Device(id: "s", name: "Stranger", kind: .desktop, status: .visible)
        coordinator.devices = [stranger]
        check("a visible device shows up to pair with", pairView?.model.nearby == [stranger])
        let row = controls(in: controller.content).compactMap { $0 as? DeviceRow }.first
        row?.onPress?()
        check("its row asks for its code", pairView?.keyTarget is CodeEntry)
        if locked {
            print("skip the entry has the keyboard")
        } else {
            check(
                "the entry has the keyboard",
                controller.panel.firstResponder === pairView?.keyTarget)
        }
        let entry = pairView?.keyTarget as? CodeEntry
        let ask = IncomingAsk(
            id: 80, deviceID: "d", senderName: "Peer", trust: "paired",
            items: [IncomingAsk.Item(kind: "file", path: "a.txt")], totalSize: 1)
        coordinator.handle(.ask(ask))
        check("an Ask goes over pairing", controller.content is IncomingView)
        coordinator.receive.answer(80, accept: false)
        check("pairing comes back behind it", pairView?.keyTarget is CodeEntry)
        (pairView?.keyTarget as? CodeEntry)?.take("123456")
        check("the sixth digit starts pairing", core.pairs.first?.code == "123456")
        check("with the chosen device", core.pairs.first?.id == "s")
        check("the rebuilt view is the one on show", entry !== pairView?.keyTarget)
        coordinator.handle(.pairFailed(id: 90, reason: "confirmation_failed"))
        guard case .entry(_, let notice?) = pairView?.model.phase else {
            check("a wrong code says so", false)
            return
        }
        check("a wrong code says so", notice == UIString.pairFailedInvalidCode.text)
        (pairView?.keyTarget as? CodeEntry)?.take("654321")
        coordinator.handle(
            .paired(
                id: 90,
                PairedDevice(deviceID: "s", name: "Stranger", os: "windows", autoAccept: false)))
        guard case .paired = pairView?.model.phase else {
            check("paired shows", false)
            return
        }
        press(check: check)
        check("Close leaves pairing", coordinator.pairing.phase == nil)
        check("idle comes back after pairing", controller.content is IdleView)

        addRow?.onPress?()
        controls(in: controller.content).compactMap { $0 as? DeviceRow }.first?.onPress?()
        let escape = NSEvent.keyEvent(
            with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0,
            context: nil, characters: "\u{1b}", charactersIgnoringModifiers: "\u{1b}",
            isARepeat: false, keyCode: 53)
        if let escape {
            (pairView?.keyTarget as? CodeEntry)?.keyDown(with: escape)
        }
        check("Esc in the entry closes the panel", !controller.isOpen)
        check("and ends pairing", coordinator.pairing.phase == nil)
        controller.open()

        let notifier = StandInNotifier()
        coordinator.notifier = notifier
        coordinator.screenIsLocked = { true }
        coordinator.handle(.ask(ask))
        check("a locked screen gets a notification with the panel open", notifier.posted == [80])
        coordinator.screenIsLocked = { false }
        coordinator.receive.answer(80, accept: false)
        check("the answer takes it away", notifier.removed == [80])
        coordinator.notifier = nil
        controller.close()
    }

    /// Presses the plain or the primary button of a `TransferView`.
    private func press(primary: Bool = false, check: (String, Bool) -> Void) {
        let buttons = controls(in: controller.content).compactMap { $0 as? ActionButton }
        guard let button = primary ? buttons.last : buttons.first else {
            check("a button to press", false)
            return
        }
        button.onPress?()
    }

    private func wait(until done: () -> Bool) {
        let deadline = Date(timeIntervalSinceNow: 3)
        while !done(), Date() < deadline {
            settle()
        }
    }

    /// Times a click to the end of the content's first draw. That is the app's share: the window
    /// server still has to composite the frame. On a locked screen nothing is shown, so a figure
    /// says little and the check is skipped.
    private func timeOpen(
        _ name: String,
        locked: Bool,
        check: (String, Bool) -> Void,
        skip: (String) -> Void
    ) {
        var drawn: Date?
        controller.onContentDraw = { drawn = drawn ?? Date() }
        defer { controller.onContentDraw = nil }
        let start = Date()
        controller.statusItem.button?.performClick(nil)
        let deadline = Date(timeIntervalSinceNow: 1)
        while drawn == nil, Date() < deadline {
            settle()
        }
        let seconds = drawn?.timeIntervalSince(start)
        print("\(name): \(seconds.map { String(format: "%.1f ms", $0 * 1000) } ?? "no draw")")
        if locked {
            skip(name)
        } else {
            check(name, (seconds ?? .infinity) < 0.1)
        }
    }

    private func settle() {
        RunLoop.current.run(mode: .default, before: Date(timeIntervalSinceNow: 0.05))
    }

}

/// Carries the system's answer from its queue to the wait on main.
private nonisolated final class CategoryBox: @unchecked Sendable {
    var names: Set<String>?
}

/// Records notifications instead of showing them.
private final class StandInNotifier: AskNotifier {
    var onAnswer: ((UInt64, Bool) -> Void)?
    var onOpen: (() -> Void)?
    private(set) var posted: [UInt64] = []
    private(set) var removed: [UInt64] = []

    func post(_ ask: IncomingModel) {
        posted.append(ask.id)
    }

    func remove(_ id: UInt64) {
        removed.append(id)
    }
}

/// Records what the send and receive paths ask of the core. A device `x` lives at `x.local.`.
/// Follows its own `set`, as the system does, unless it refuses.
private final class StandInLoginItem: LoginItem {
    var state = LoginStart.off
    var refuses = false
    private(set) var changes: [Bool] = []

    func set(_ on: Bool) -> Bool {
        changes.append(on)
        guard !refuses else { return false }
        state = on ? .on : .off
        return true
    }
}

private final class StandInCore: SendCore, ReceiveCore, PairCore, VisibleCore, PeerListCore {
    private(set) var requests: [SendRequest] = []
    private(set) var cancelled: [UInt64] = []
    private(set) var answers: [(id: UInt64, accept: Bool)] = []
    private(set) var visible: [Bool] = []
    private(set) var hidden = 0
    private(set) var pairs: [(code: String, id: String)] = []
    private(set) var autoAccept: [(id: String, on: Bool)] = []
    private(set) var allowControl: [(id: String, on: Bool)] = []
    private(set) var names: [(id: String, name: String?)] = []
    private(set) var forgotten: [String] = []
    private(set) var destinations: [String] = []

    func showCode() -> String? {
        "654321"
    }

    func hideCode() {
        hidden += 1
    }

    func pair(code: String, with id: String) -> UInt64? {
        pairs.append((code, id))
        return 90
    }

    func setVisible(_ visible: Bool) {
        self.visible.append(visible)
    }

    func setAutoAccept(_ deviceID: String, _ on: Bool) -> Bool {
        autoAccept.append((deviceID, on))
        return true
    }

    func setAllowControl(_ deviceID: String, _ on: Bool) -> Bool {
        allowControl.append((deviceID, on))
        return true
    }

    func setName(_ deviceID: String, _ name: String?) -> Bool {
        names.append((deviceID, name))
        return true
    }

    func forget(_ deviceID: String) -> Bool {
        forgotten.append(deviceID)
        return true
    }

    func setDestination(_ path: String) {
        destinations.append(path)
    }

    func destination(of id: String) -> SendDestination? {
        SendDestination(host: "\(id).local.", port: 1, deviceID: "id-\(id)", heif: true)
    }

    func send(_ request: SendRequest) -> Result<UInt64, CoreDevice.Failure> {
        requests.append(request)
        return .success(UInt64(requests.count))
    }

    func cancel(_ id: UInt64) {
        cancelled.append(id)
    }

    func respond(toAsk id: UInt64, accept: Bool) {
        answers.append((id, accept))
    }
}
