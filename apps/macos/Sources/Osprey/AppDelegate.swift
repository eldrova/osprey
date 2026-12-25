import AppKit

final class AppDelegate: NSObject, NSApplicationDelegate {
    private let mode: AppMode
    private var controller: PanelController?
    private var coordinator: SendCoordinator?
    private var directory: DeviceDirectory?
    private var probe: DiscoveryProbe?
    private var idleProbe: IdleProbe?
    private var finderService: FinderService?
    private let remoteControl = RemoteControl()

    init(mode: AppMode) {
        self.mode = mode
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let controller = PanelController()
        self.controller = controller
        let coordinator = SendCoordinator(panel: controller)
        self.coordinator = coordinator
        switch mode {
        case .selfTest:
            // Next turn of the run loop, once the status item has its window. Not on the main
            // queue, which would hold back the tasks and blocks the test waits for.
            RunLoop.main.perform {
                MainActor.assumeIsolated {
                    exit(SelfTest(controller: controller, coordinator: coordinator).run())
                }
            }
        case .run(let options):
            // A second instance on this Mac must leave the real one's copies alone.
            if options.dataDir == nil {
                MediaConversion.sweep()
                coordinator.loginItem = SystemLoginItem()
                let service = FinderService { [weak coordinator] in
                    coordinator?.received(fromFinder: $0)
                }
                finderService = service
                NSApp.servicesProvider = service
            }
            if let seconds = options.idleSeconds {
                let idle = IdleProbe(seconds: seconds)
                idleProbe = idle
                idle.start()
            }
            startDirectory(options)
        }
    }

    func applicationWillTerminate(_ notification: Notification) {
        directory?.stop()
        if case .run(let options) = mode, options.dataDir == nil {
            MediaConversion.sweep()
        }
    }

    /// Only the real app has one identity to keep. `--data-dir` is for a second instance on this
    /// Mac, which must be another device, so it keeps its identity in memory. The key that signs
    /// its peers.json lives there too, so each such run needs a data folder of its own: one
    /// left by an earlier run does not verify and the core does not start.
    private func startDirectory(_ options: AppOptions) {
        let vault: any SecretVault = options.dataDir == nil ? IdentityVault() : MemoryVault()
        CoreDevice.start(config: AppPaths.config(options: options), vault: vault) { [weak self] in
            switch $0 {
            case .success(let core):
                self?.attach(core, options)
            case .failure(let error):
                NSLog("Osprey: the core did not start: %d", error.code)
                if options.isProbe {
                    exit(1)
                }
                self?.coordinator?.notStarted = true
            }
        }
    }

    private func attach(_ core: CoreDevice, _ options: AppOptions) {
        guard let coordinator else { return }
        let directory = DeviceDirectory(
            core: core, addresses: KnownAddresses.load(AppPaths.addressFile(options: options)))
        self.directory = directory
        coordinator.onPanelOpen = { [weak directory] in directory?.panelOpened() }
        coordinator.flow.core = directory
        coordinator.receive.core = directory
        coordinator.receive.folder = AppPaths.receiveFolder(options: options)
        coordinator.pairing.core = directory
        coordinator.visibility.core = directory
        coordinator.peers = directory
        directory.onDevicesChanged = { [weak coordinator, weak directory] in
            guard let directory else { return }
            coordinator?.devices = directory.devices
        }
        directory.onPairedChanged = { [weak coordinator, weak directory] in
            guard let directory else { return }
            coordinator?.paired = directory.paired
        }
        directory.onTransfer = { [weak coordinator] event in
            coordinator?.handle(event)
        }
        attachControl(core, directory: directory, coordinator: coordinator)
        if let seconds = options.probeSeconds {
            let probe = DiscoveryProbe(
                directory: directory,
                seconds: seconds,
                coordinator: coordinator,
                options: options)
            self.probe = probe
            probe.start()
        } else if let notifier = UserNotifier.make() {
            coordinator.notifier = notifier
            // The system's dialog would wait for a person, and an idle probe runs unattended.
            if options.idleSeconds == nil {
                notifier.requestPermission()
            }
            coordinator.followScreenLock()
        }
        idleProbe?.attach(directory)
        directory.start()
    }

    /// Only the real app posts input: a probe or a second instance must not drive this Mac.
    private func attachControl(_ core: CoreDevice, directory: DeviceDirectory, coordinator: SendCoordinator) {
        guard case .run(let options) = mode, options.dataDir == nil, !options.isProbe,
            options.idleSeconds == nil
        else { return }
        let control = remoteControl
        directory.onControl = { [weak control] in control?.handle($0) }
        coordinator.canPostInput = { [weak control] in control?.trusted ?? false }
        coordinator.askForAccess = { [weak control] in control?.askForAccess() }
        control.onChange = { [weak coordinator, weak controller, weak control] in
            controller?.controlled = control?.sessions.isEmpty == false
            coordinator?.refreshSettings()
        }
        controller?.onEndControl = { [weak control] in control?.endAll() }
        let opened = coordinator.onPanelOpen
        coordinator.onPanelOpen = { [weak control] in
            control?.refresh()
            opened?()
        }
        control.attach(core)
    }
}
