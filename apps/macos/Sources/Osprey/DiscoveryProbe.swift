import Foundation

/// `--discovery-probe <seconds>`: logs what this instance sees, with times, and exits by itself.
/// `scripts/check-discovery.sh` runs two of these from the bundle and reads the logs.
///
/// `visibleAfter` after its record is registered, this instance turns visible, so the other side
/// must see the TXT record change and the core's `accepting` follow it. A fixed delay, not the
/// first named peer: on a network with other devices that peer is not the other probe, and both
/// probes would be visible before they ever saw each other hidden.
///
/// The rest acts with no person there, so only a debug build has it (see `Launch`): a release
/// probe sends nothing, accepts nothing and never pairs.
///
/// With `--send-probe`, the first peer that accepts gets that path through the same
/// `SendCoordinator` calls a drop on the panel and a click on its row go through, and this logs
/// each phase. With `--accept-probe`, this presses Accept on every Ask, into its own data folder,
/// so one probe can send to another. That is off by default, because a probe turns visible to the
/// whole network. An Ask holds peer text, so the log gets no more than whether its preview decoded.
///
/// With `--show-code-probe`, this presses Add new device and writes the code to a file. With
/// `--enter-code-probe`, this reads that file and types the code for the first visible device,
/// through the same `PairFlow` as the panel, so two probes pair. A send then waits for the pairing.
/// `--auto-accept-probe` turns auto-accept on for whoever pairs with the side showing the code. The
/// code is logged by no one, and is good for one short pairing between probes.
final class DiscoveryProbe {
    private let directory: DeviceDirectory
    private let seconds: Int
    private let coordinator: SendCoordinator
    #if DEBUG
    private var sendPath: String?
    #endif
    private let options: AppOptions
    private var visible = false
    /// Long enough for both probes of `check-discovery.sh` to see each other hidden first.
    static let visibleAfter: DispatchTimeInterval = .seconds(3)
    private var paired = false

    init(
        directory: DeviceDirectory,
        seconds: Int,
        coordinator: SendCoordinator,
        options: AppOptions
    ) {
        self.directory = directory
        self.seconds = seconds
        self.coordinator = coordinator
        self.options = options
        #if DEBUG
        sendPath = options.sendPath
        #endif
        // A probe is no person's accept, so it must never reach the real clipboard.
        coordinator.pasteboard = .withUniqueName()
    }

    /// Call before `directory.start()`, so the first events are logged.
    func start() {
        log("started pid \(ProcessInfo.processInfo.processIdentifier)")
        directory.onEvent = { [weak self] event in self?.handle(event) }
        let flow = coordinator.flow
        let panel = flow.onChange
        flow.onChange = { [weak self] in
            panel?()
            self?.log("send \(flow.model.map { String(describing: $0.phase) } ?? "none")")
        }
        let transfers = directory.onTransfer
        directory.onTransfer = { [weak self] event in
            transfers?(event)
            if case .ask(let ask) = event, let self {
                self.logAsk(ask)
            }
            if case .autoAccepted = event {
                self?.log("auto-accepted, panel shows \(self?.coordinator.panelState ?? "")")
            }
            if case .paired(_, let device) = event {
                self?.didPair(device)
            }
            if case .pairFailed(_, let reason) = event {
                self?.log("pair-failed \(reason)")
            }
            if case .ended(let end) = event {
                self?.log(
                    "ended \(end.direction) \(end.state) \(end.reason ?? "-") "
                        + "files=\(end.files?.count ?? 0) texts=\(end.texts?.count ?? 0) "
                        + "urls=\(end.urls?.count ?? 0)")
            }
        }
        let seconds = seconds
        DispatchQueue.main.asyncAfter(deadline: .now() + .seconds(seconds)) { [weak self] in
            MainActor.assumeIsolated { self?.finish() }
        }
        #if DEBUG
        if let file = options.showCodeFile {
            DispatchQueue.main.async { [weak self] in
                MainActor.assumeIsolated { self?.showCode(into: file) }
            }
        }
        #endif
        // `osprey_stop` can take 3 s, and this holds if the main thread ever hangs.
        Thread.detachNewThread {
            Foundation.sleep(UInt32(seconds + 6))
            _exit(2)
        }
    }

    /// Through the same call as the panel's Accept button, so a send proves that path.
    private func logAsk(_ ask: IncomingAsk) {
        let receive = coordinator.receive
        let model = receive.asks.first { $0.id == ask.id }
        let preview = model?.preview.map { "\($0.width)x\($0.height)" } ?? "none"
        log("ask preview=\(ask.previewJPEG != nil) decoded=\(preview)")
        #if DEBUG
        if options.acceptsAsks {
            receive.answer(ask.id, accept: true)
            log("accepted, panel shows \(coordinator.panelState)")
        }
        #endif
    }

    /// Whether this probe pairs, which keeps it out of visible mode.
    private var pairs: Bool {
        #if DEBUG
        options.showCodeFile != nil || options.enterCodeFile != nil
        #else
        false
        #endif
    }

    #if DEBUG
    private func showCode(into file: String) {
        coordinator.pairing.begin()
        guard case .code(let code) = coordinator.pairing.phase else {
            log("no code")
            return
        }
        try? Data(code.utf8).write(to: URL(fileURLWithPath: file), options: .atomic)
        log("code on show, visible=\(coordinator.visibility.isOn)")
    }

    private func enterCode(from file: String) {
        guard !paired, coordinator.pairing.phase == nil else { return }
        guard let device = coordinator.devices.first(where: { $0.status == .visible }),
            let code = try? String(contentsOfFile: file, encoding: .utf8)
        else {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.2) { [weak self] in
                MainActor.assumeIsolated { self?.enterCode(from: file) }
            }
            return
        }
        coordinator.pairing.choose(device)
        coordinator.pairing.submit(code)
        log("code typed, panel shows \(String(describing: coordinator.pairing.phase).prefix(7))")
    }
    #endif

    private func didPair(_ device: PairedDevice) {
        paired = true
        log(
            "paired \(device.advertisedID) list=\(directory.paired.count) "
                + "visible=\(coordinator.visibility.isOn)")
        coordinator.pairing.cancel()
        #if DEBUG
        if options.autoAcceptsPaired {
            log("auto-accept \(directory.setAutoAccept(device.deviceID, true))")
        }
        #endif
    }

    private func handle(_ event: DeviceDirectory.Event) {
        switch event {
        case .registered:
            log("registered")
            if !pairs {
                DispatchQueue.main.asyncAfter(deadline: .now() + Self.visibleAfter) { [weak self] in
                    guard let self, !self.visible else { return }
                    self.visible = true
                    self.directory.setVisible(true)
                    self.log("visible")
                }
            }
        case .failed(let what):
            log("failed \(what)")
        case .browser(let state):
            log("browser \(state)")
        case .peer(.added(let peer)):
            log("added \(peer.record.id) vis=\(peer.record.visibility.rawValue)")
        case .peer(.changed(let peer)):
            log("changed \(peer.record.id) vis=\(peer.record.visibility.rawValue)")
        case .peer(.removed(let peer)):
            log("removed \(peer.record.id)")
        case .resolved(let peer, let target):
            log("resolved \(peer.record.id) \(target.host) \(target.port)")
        case .named(let peer, let info):
            log(
                "named \(peer.record.id) \(info.name.debugDescription) trust=\(info.trust) "
                    + "accepting=\(info.accepting)")
            #if DEBUG
            if let file = options.enterCodeFile {
                enterCode(from: file)
            }
            if info.accepting, !pairs || info.trust == "paired", let path = sendPath {
                sendPath = nil
                let id = peer.record.id
                // After the directory's own handling of this event, which fills `devices`.
                DispatchQueue.main.async { [weak self] in
                    MainActor.assumeIsolated {
                        self?.coordinator.probeSend([path], to: id)
                    }
                }
            }
            #endif
        case .notNamed(let peer, let reason):
            log("not-named \(peer.record.id) \(reason)")
        }
    }

    private func finish() {
        coordinator.pasteboard.releaseGlobally()
        directory.stop()
        log("exit")
        exit(0)
    }

    private func log(_ text: String) {
        let time = String(format: "%.3f", Date().timeIntervalSince1970)
        FileHandle.standardOutput.write(Data("\(time) \(text)\n".utf8))
    }
}
