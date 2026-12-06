import Foundation
import Network
import SystemConfiguration
import dnssd

/// Where the app keeps its data and how it names itself to peers.
struct AppPaths {
    /// The core takes 1 to 255 bytes for a name or a model.
    static func clipped(_ text: String, fallback: String = "Mac") -> String {
        var text = text
        while text.utf8.count > 255 {
            text.removeLast()
        }
        return text.isEmpty ? fallback : text
    }

    /// The core's own files go here, and `addresses.json` beside them.
    static func dataFolder(options: AppOptions) -> URL {
        let support = FileManager.default.urls(
            for: .applicationSupportDirectory, in: .userDomainMask)[0]
        return options.dataDir.map(URL.init(fileURLWithPath:))
            ?? support.appending(path: "Mac2Windows")
    }

    /// Where paired devices were last found, for `DirectTries`.
    static func addressFile(options: AppOptions) -> URL {
        dataFolder(options: options).appending(path: KnownAddresses.fileName)
    }

    static func config(options: AppOptions, settings: AppSettings = AppSettings()) -> CoreConfig {
        let files = FileManager.default
        let downloads = files.urls(for: .downloadsDirectory, in: .userDomainMask)[0]
        let data = options.dataDir.map(URL.init(fileURLWithPath:))
        let name =
            options.isProbe
            ? "Probe \(ProcessInfo.processInfo.processIdentifier)"
            : SCDynamicStoreCopyComputerName(nil, nil) as String? ?? ""
        return CoreConfig(
            name: clipped(name),
            model: clipped(hardwareModel),
            dataDir: dataFolder(options: options).path,
            destination: data?.appending(path: "received").path
                ?? settings.usableReceiveFolder ?? downloads.path,
            heif: MediaConversion.canReadHEIF)
    }

    static func receiveFolder(
        options: AppOptions, settings: AppSettings = AppSettings()
    ) -> ReceiveFolder {
        receiveFolder(path: config(options: options, settings: settings).destination)
    }

    static func receiveFolder(path: String) -> ReceiveFolder {
        let downloads = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask)[0]
        return ReceiveFolder(path: path, downloads: downloads.path)
    }

    private static var hardwareModel: String {
        var size = 0
        guard sysctlbyname("hw.model", nil, &size, nil, 0) == 0, size > 0 else { return "" }
        var bytes = [UInt8](repeating: 0, count: size)
        guard sysctlbyname("hw.model", &bytes, &size, nil, 0) == 0 else { return "" }
        return String(decoding: bytes.prefix { $0 != 0 }, as: UTF8.self)
    }
}

extension SendDestination {
    init(target: ServiceResolver.Target, info: DeviceInfo) {
        self.init(host: target.host, port: target.port, deviceID: info.deviceID, heif: info.heif)
    }
}

/// Which peers get another look-up. A firewall prompt on the other side or a Wi-Fi blip fails one
/// look-up and nothing else would start the next, so the row would stay away until the peer's
/// record changed. The tries are limited, because anyone can advertise a record that never
/// answers, and a peer that proved to be something else gets no more.
struct LookUpRetries {
    static let delay: TimeInterval = 30
    static let limit = 10
    private static let reasons: Set<String> = ["connection", "resolve", "refused"]

    private var failures: [String: Int] = [:]

    /// True when `id` gets another try.
    mutating func failed(_ id: String, reason: String) -> Bool {
        guard Self.reasons.contains(reason) else { return false }
        let count = failures[id, default: 0] + 1
        failures[id] = count
        return count < Self.limit
    }

    mutating func clear(_ id: String) {
        failures[id] = nil
    }
}

/// The devices on this network: advertises this one, follows the others, and asks the core who
/// each of them is.
final class DeviceDirectory: SendCore, ReceiveCore, PairCore, VisibleCore, PeerListCore {
    enum Event {
        case registered
        case failed(String)
        case browser(String)
        case peer(PeerChange)
        case resolved(Peer, ServiceResolver.Target)
        case named(Peer, DeviceInfo)
        case notNamed(Peer, String)
    }

    /// After mDNSResponder restarts or a browse fails. Runs only while something is broken.
    private static let retryDelay: TimeInterval = 5

    private let core: CoreDevice
    private let advertiser: ServiceAdvertiser
    private let browser: PeerBrowser
    private var resolvers: [String: ServiceResolver] = [:]
    /// Each look-up with the instance it looked up and where that went. A record proves
    /// nothing, so `targets` takes that place only once the certificate has matched.
    private var lookUps: [UInt64: (peer: Peer, target: ServiceResolver.Target)] = [:]
    /// Peers whose running look-up started before a change of their record, their instance or
    /// this device's trust, so its answer starts one more.
    private var outdated: Set<String> = []
    private var retries: [DispatchWorkItem] = []
    private var lookUpRetries = LookUpRetries()
    /// The peers waiting for the next round. One round covers them all, so a crowd of failing
    /// records adds no timers.
    private var retrying: Set<String> = []
    private(set) var peers: [String: Peer] = [:]
    private(set) var names: [String: DeviceInfo] = [:]
    /// Where each peer was last found. A peer that restarts on a new port leaves and comes back,
    /// so a stale port does not outlive its record.
    private var targets: [String: ServiceResolver.Target] = [:]
    /// The instance whose look-up gave each peer its name and target, so that instance reaching
    /// another device later takes them away.
    private var namedBy: [String: ServiceName] = [:]
    /// Paired devices tried at their last known address, which a fake that holds the instance
    /// name for their id and never answers cannot hide.
    private var direct: DirectTries
    var onEvent: ((Event) -> Void)?
    /// A transfer's or a pairing's events, for whichever of the panel or a probe takes them.
    var onTransfer: ((CoreEvent) -> Void)?
    /// `control_started` and `control_ended`.
    var onControl: ((CoreEvent) -> Void)?
    /// `devices` may have changed. Apart from `onEvent`, which a probe takes for itself.
    var onDevicesChanged: (() -> Void)?
    private(set) var paired: [PairedDevice] = []
    /// `paired` may have changed.
    var onPairedChanged: (() -> Void)?

    var devices: [Device] {
        Device.list(peers: peers, names: names, direct: direct.rows.mapValues(\.info))
    }

    /// `addresses` is where paired devices were last found, which only a browsed look-up that
    /// proved a paired device's whole device id writes.
    init(core: CoreDevice, addresses: KnownAddresses = KnownAddresses()) {
        self.core = core
        direct = DirectTries(known: addresses)
        browser = PeerBrowser(ownID: core.advertisedID)
        advertiser = ServiceAdvertiser(
            port: core.port,
            record: ServiceRecord(id: core.advertisedID, visibility: .paired))
    }

    func start() {
        core.onEvent = { [weak self] event in self?.handle(event) }
        advertiser.onResult = { [weak self] error in self?.advertiserFinished(error) }
        browser.onChanges = { [weak self] changes in self?.handle(changes) }
        browser.onState = { [weak self] state in self?.handle(state) }
        reloadPaired()
        advertiser.start()
        browser.start()
    }

    /// Nil until both the resolve and the look-up have answered for this peer, or a direct try
    /// found it. A direct row stands only while no browsed look-up proved the device, so it goes
    /// first, as in `Device.list`.
    func destination(of id: String) -> SendDestination? {
        if let found = direct.rows[id] {
            return SendDestination(target: found.target, info: found.info)
        }
        guard let target = targets[id], let info = names[id] else { return nil }
        return SendDestination(target: target, info: info)
    }

    /// The panel opened: each paired device that no proven browsed instance stands for is tried
    /// once at its last known address. A browsed look-up of the same id may be running, since
    /// a fake's retries can hold one most of the time, so it does not hold this back. A failure
    /// tries nothing again before the next open.
    func panelOpened() {
        for attempt in direct.due(browsed: names) {
            let request = LookUpRequest(
                host: attempt.target.host, port: attempt.target.port, advertisedID: attempt.id)
            if let lookUp = core.lookUp(request) {
                direct.started(lookUp, attempt)
            }
        }
    }

    func send(_ request: SendRequest) -> Result<UInt64, CoreDevice.Failure> {
        core.send(request)
    }

    func cancel(_ id: UInt64) {
        core.cancel(id)
    }

    func respond(toAsk id: UInt64, accept: Bool) {
        core.respond(toAsk: id, accept: accept)
    }

    func showCode() -> String? {
        core.showCode()
    }

    func hideCode() {
        core.hideCode()
    }

    func pair(code: String, with id: String) -> UInt64? {
        guard let target = destination(of: id) else { return nil }
        return core.pair(
            PairRequest(
                host: target.host, port: target.port, code: code, deviceID: target.deviceID))
    }

    func forget(_ deviceID: String) -> Bool {
        guard core.forget(deviceID) else { return false }
        reloadPaired()
        // The row must go now, and a look-up decides whether it comes back as a stranger.
        let id = String(deviceID.prefix(ServiceRecord.idLength))
        names[id] = nil
        onDevicesChanged?()
        lookUpAgain(id)
        return true
    }

    func setAutoAccept(_ deviceID: String, _ on: Bool) -> Bool {
        guard core.setAutoAccept(deviceID, on) else { return false }
        reloadPaired()
        return true
    }

    func setAllowControl(_ deviceID: String, _ on: Bool) -> Bool {
        guard core.setAllowControl(deviceID, on) else { return false }
        reloadPaired()
        return true
    }

    /// The core answers a look-up of a paired device with the name given here, so its row
    /// takes a new name from a look-up made after the change.
    func setName(_ deviceID: String, _ name: String?) -> Bool {
        guard core.setName(deviceID, name) else { return false }
        reloadPaired()
        lookUpAgain(String(deviceID.prefix(ServiceRecord.idLength)))
        return true
    }

    func setDestination(_ path: String) {
        core.setDestination(path)
    }

    private func reloadPaired() {
        // A list that cannot be read prunes nothing.
        guard let list = core.pairedDevices() else { return }
        paired = list
        let rows = direct.setPaired(list)
        browser.prefer(Set(list.map(\.advertisedID)))
        if rows {
            onDevicesChanged?()
        }
        onPairedChanged?()
    }

    /// `looked_up.trust` is this device's own record, so a pairing or a removal leaves a cached
    /// row out of date until the next look-up.
    private func lookUpAgain(_ id: String) {
        guard let peer = peers[id] else { return }
        lookUp(peer)
    }

    /// Takes this device off the network, then stops the core.
    func stop() {
        retries.forEach { $0.cancel() }
        retries = []
        advertiser.onResult = nil
        browser.onChanges = nil
        browser.onState = nil
        advertiser.stop()
        browser.stop()
        resolvers.values.forEach { $0.cancel() }
        resolvers = [:]
        core.stop()
    }

    /// `VisibleMode` holds the timer that ends this.
    func setVisible(_ visible: Bool) {
        core.setVisible(visible)
        advertiser.record.visibility = visible ? .everyone : .paired
    }

    private func handle(_ changes: [PeerChange]) {
        for change in changes {
            switch change {
            case .added(let peer), .changed(let peer):
                peers[peer.record.id] = peer
                onEvent?(.peer(change))
                onDevicesChanged?()
                // A change of `vis` can change `accepting`, and a failed look-up gets a new try.
                lookUpRetries.clear(peer.record.id)
                lookUp(peer)
            case .removed(let peer):
                let id = peer.record.id
                peers[id] = nil
                names[id] = nil
                targets[id] = nil
                namedBy[id] = nil
                retrying.remove(id)
                outdated.remove(id)
                lookUpRetries.clear(id)
                // An answer to an old look-up has no place left to go, and must not hold back
                // the look-up of the peer's return.
                lookUps = lookUps.filter { $0.value.peer.record.id != id }
                resolvers.removeValue(forKey: id)?.cancel()
                onEvent?(.peer(change))
                onDevicesChanged?()
            }
        }
    }

    private func lookUp(_ peer: Peer) {
        let id = peer.record.id
        // Each look-up holds a core thread, so a peer that keeps changing its record gets one
        // at a time, and its answer starts the next.
        guard !lookingUp(id) else {
            outdated.insert(id)
            return
        }
        resolvers.removeValue(forKey: id)?.cancel()
        let resolver = ServiceResolver()
        resolvers[id] = resolver
        resolver.start(peer.service) { [weak self] target in
            guard let self else { return }
            resolvers[id] = nil
            guard let target else {
                notNamed(peer, reason: "resolve")
                return
            }
            onEvent?(.resolved(peer, target))
            let request = LookUpRequest(
                host: target.host, port: target.port, advertisedID: id)
            guard let lookUp = core.lookUp(request) else {
                notNamed(peer, reason: "refused")
                return
            }
            lookUps[lookUp] = (peer, target)
        }
    }

    private func lookingUp(_ id: String) -> Bool {
        lookUps.values.contains { $0.peer.record.id == id }
    }

    /// After an answer that started before a change: the peer on the list now gets its own
    /// look-up, unless the answer's own change already started one.
    private func followUp(_ id: String) {
        guard let peer = peers[id], resolvers[id] == nil, !lookingUp(id) else { return }
        lookUp(peer)
    }

    private func notNamed(_ peer: Peer, reason: String) {
        onEvent?(.notNamed(peer, reason))
        let id = peer.record.id
        guard lookUpRetries.failed(id, reason: reason) else { return }
        if retrying.isEmpty {
            afterDelay(LookUpRetries.delay) { [weak self] in self?.retryLookUps() }
        }
        retrying.insert(id)
    }

    private func retryLookUps() {
        let due = retrying
        retrying = []
        for id in due {
            if let peer = peers[id] {
                lookUp(peer)
            }
        }
    }

    private func handle(_ event: CoreEvent) {
        switch event {
        case .lookedUp(let lookUp, let info):
            // A direct try has no instance, and never goes through the browsed retries.
            if let outcome = direct.answered(lookUp, with: info, browsed: names) {
                directChanged(outcome)
                return
            }
            guard let (peer, target) = lookUps.removeValue(forKey: lookUp),
                peers[peer.record.id] != nil
            else { return }
            let id = peer.record.id
            let wasOutdated = outdated.remove(id) != nil
            lookUpRetries.clear(id)
            names[id] = info
            targets[id] = target
            namedBy[id] = peer.service
            direct.browsed(id, named: info, at: target)
            onEvent?(.named(peer, info))
            onDevicesChanged?()
            // The instance keeps its id's place against records that came after it.
            browser.prove(peer.service)
            if wasOutdated {
                followUp(id)
            }
        case .lookUpFailed(let lookUp, let reason):
            if let outcome = direct.failed(lookUp) {
                directChanged(outcome)
                return
            }
            guard let peer = lookUps.removeValue(forKey: lookUp)?.peer,
                peers[peer.record.id] != nil
            else { return }
            let id = peer.record.id
            let wasOutdated = outdated.remove(id) != nil
            notNamed(peer, reason: reason)
            if reason == "identity" {
                // The instance's place is another device, so what its look-up proved before no
                // longer holds, and the next instance of the id gets a look-up.
                if namedBy[id] == peer.service {
                    names[id] = nil
                    targets[id] = nil
                    namedBy[id] = nil
                    onDevicesChanged?()
                }
                browser.refuse(peer)
            }
            if wasOutdated {
                followUp(id)
            }
        case .paired(_, let device):
            reloadPaired()
            lookUpAgain(device.advertisedID)
            onTransfer?(event)
        case .ask, .autoAccepted, .progress, .ended, .pairFailed:
            onTransfer?(event)
        case .controlStarted, .controlEnded:
            onControl?(event)
        case .other:
            break
        }
    }

    private func directChanged(_ outcome: DirectTries.Outcome) {
        if outcome != .unchanged {
            onDevicesChanged?()
        }
    }

    private func advertiserFinished(_ error: DNSServiceErrorType) {
        if error == kDNSServiceErr_NoError {
            onEvent?(.registered)
            return
        }
        onEvent?(.failed("register \(error)"))
        afterDelay { [weak self] in self?.advertiser.start() }
    }

    private func handle(_ state: NWBrowser.State) {
        onEvent?(.browser(String(describing: state)))
        if case .failed = state {
            browser.stop()
            afterDelay { [weak self] in self?.browser.start() }
        }
    }

    private func afterDelay(_ delay: TimeInterval = retryDelay, _ work: @escaping () -> Void) {
        retries.removeAll(where: \.isCancelled)
        var item: DispatchWorkItem?
        item = DispatchWorkItem { [weak self] in
            MainActor.assumeIsolated {
                self?.retries.removeAll { $0 === item }
                work()
                item = nil
            }
        }
        if let item {
            retries.append(item)
            DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: item)
        }
    }
}
