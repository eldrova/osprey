import Network

/// Watches the network for peers through `NWBrowser`, which calls back when something changes.
/// Nothing here polls: the only timer is the owner's retry after a failure.
final class PeerBrowser {
    private var browser: NWBrowser?
    private var table: PeerTable
    /// The browser's whole current list.
    private var services: [BrowsedService] = []
    var onChanges: (([PeerChange]) -> Void)?
    var onState: ((NWBrowser.State) -> Void)?

    init(ownID: String) {
        table = PeerTable(ownID: ownID)
    }

    func start() {
        let parameters = NWParameters.tcp
        parameters.includePeerToPeer = false
        let browser = NWBrowser(
            for: .bonjourWithTXTRecord(type: ServiceType.name, domain: nil), using: parameters)
        browser.stateUpdateHandler = { [weak self] state in
            MainActor.assumeIsolated { self?.onState?(state) }
        }
        browser.browseResultsChangedHandler = { [weak self] results, _ in
            MainActor.assumeIsolated {
                self?.update(results.compactMap(Self.service))
            }
        }
        self.browser = browser
        browser.start(queue: .main)
    }

    /// Ends the browse. The peers it knew go as removed.
    func stop() {
        browser?.stateUpdateHandler = nil
        browser?.browseResultsChangedHandler = nil
        browser?.cancel()
        browser = nil
        update([])
    }

    /// Takes the ids of paired devices, which may push others out of a full table.
    func prefer(_ ids: Set<String>) {
        table.preferred = ids
        update(services)
    }

    /// A look-up proved the device behind `service`, which then keeps its id's place. The
    /// changes come back through `onChanges` before this returns.
    func prove(_ service: ServiceName) {
        table.prove(service)
        update(services)
    }

    /// A look-up of `peer` reached another device, so the next instance of its id takes its
    /// place, or the id goes. The changes come back through `onChanges` before this returns.
    func refuse(_ peer: Peer) {
        table.refuse(peer)
        update(services)
    }

    private func update(_ services: [BrowsedService]) {
        self.services = services
        let changes = table.update(services)
        if !changes.isEmpty {
            onChanges?(changes)
        }
    }

    /// Nil until the TXT record has arrived. That result then comes back as a change.
    private nonisolated static func service(_ result: NWBrowser.Result) -> BrowsedService? {
        guard case .service(let name, let type, let domain, _) = result.endpoint,
            case .bonjour(let txt) = result.metadata
        else { return nil }
        return BrowsedService(
            service: ServiceName(name: name, type: type, domain: domain),
            txt: txt.dictionary)
    }
}
