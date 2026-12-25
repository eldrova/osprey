import Network

/// The DNS-SD service type of docs/protocol.md section 1.
enum ServiceType {
    static let name = "_osprey._tcp"
}

/// The TXT record of docs/protocol.md section 1. It comes from the network, so nothing here is
/// proven until the core has checked the peer's certificate against `id`.
struct ServiceRecord: Hashable {
    enum Visibility: String {
        case everyone = "e"
        case paired = "p"
    }

    static let currentVersion = 1
    static let idLength = 16

    var version: Int
    var id: String
    var visibility: Visibility

    init(version: Int = currentVersion, id: String, visibility: Visibility) {
        self.version = version
        self.id = id
        self.visibility = visibility
    }

    /// Nil when the record is not one of ours.
    init?(txt: [String: String]) {
        guard let v = txt["v"], !v.isEmpty, v.utf8.allSatisfy({ (48...57).contains($0) }),
            let version = Int(v), version > 0,
            let id = txt["id"], Self.isAdvertisedID(id),
            let vis = txt["vis"], let visibility = Visibility(rawValue: vis)
        else { return nil }
        self.init(version: version, id: id, visibility: visibility)
    }

    var txt: NWTXTRecord {
        NWTXTRecord(["v": String(version), "id": id, "vis": visibility.rawValue])
    }

    private static func isAdvertisedID(_ text: String) -> Bool {
        text.utf8.count == idLength
            && text.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }
}

/// What DNS-SD needs to find a service again.
struct ServiceName: Hashable {
    let name: String
    let type: String
    let domain: String
}

/// One browse result.
struct BrowsedService: Equatable {
    let service: ServiceName
    let txt: [String: String]
}

struct Peer: Hashable {
    let service: ServiceName
    let record: ServiceRecord

    /// True when the instance is the TXT `id`, the name both apps register (docs/protocol.md
    /// section 1). DNS-SD renames an instance only for a conflict. `NWBrowser` gives the bare
    /// instance label, so this compares it byte for byte: an id is lower case hex, and a name
    /// that differs only in case is not the one the apps register.
    var isNamedForID: Bool {
        service.name.utf8.elementsEqual(record.id.utf8)
    }
}

enum PeerChange: Equatable {
    case added(Peer)
    case changed(Peer)
    case removed(Peer)
}

/// Turns the browser's list of services into peers, keyed by the TXT `id`, with the rules of
/// `osprey-core::discovery::PeerTable` for several instances of one id.
///
/// A device can appear once per network interface, or with a stale instance after a crash, so
/// one id can have several services and leaves only with the last of them. A record costs
/// nothing to fake, and every device broadcasts its own id, so anyone can advertise another
/// instance with a paired device's id. Among instances of one id the one named for the id goes
/// first, then one a look-up proved, then the first by name, and an instance whose look-up
/// reached another device gives its place to the next.
struct PeerTable {
    /// Any device on the network can advertise, and each new peer costs a connection and a
    /// thread in the core, so the list has a limit far above a home network.
    static let limit = 64
    /// The instances of one id the table keeps, best first. A device registers one instance and
    /// DNS-SD may add a renamed or a stale one, so four leave room, the same four places per peer
    /// as `discovery::INSTANCE_LIMIT` on Windows. The rest wait: one comes in for each that is
    /// refused or goes, so fakes whose look-up reaches another device cannot hide a device for
    /// good, however many sort ahead of it. A fake whose look-up never connects is not refused,
    /// since a real device behind a firewall prompt fails the same way, so one that holds the
    /// name for the id keeps a renamed device out of the browse. A paired one is then reached at
    /// its last known address instead (`DirectTries`).
    static let instanceLimit = 4

    let ownID: String
    /// The ids of paired devices. They come first of all, because records cost nothing to fake
    /// and the limit must not keep a real device off the list.
    var preferred: Set<String> = []
    private(set) var peers: [String: Peer] = [:]
    /// Each id's instances, best first, at most `instanceLimit`. `peers` holds the first.
    private var candidates: [String: [Peer]] = [:]
    /// Instances whose last look-up proved the device behind their id. By name, so a change of
    /// `vis` keeps the place.
    private var proven: Set<ServiceName> = []
    /// Records whose last look-up reached another device than their id names. By name and
    /// record, so a changed record or a return to the list gets a new look-up.
    private var refused: Set<Peer> = []

    init(ownID: String) {
        self.ownID = ownID
    }

    /// The instances of `id` the table keeps, best first.
    func candidates(of id: String) -> [Peer] {
        candidates[id] ?? []
    }

    /// A look-up of `service` proved the device behind its id. The next `update` puts it first
    /// among the instances of that id not named for it.
    mutating func prove(_ service: ServiceName) {
        proven.insert(service)
        refused = refused.filter { $0.service != service }
    }

    /// A look-up of `peer` reached another device. The next `update` drops it from its id, so
    /// the next instance takes its place, and the id leaves with the last one.
    mutating func refuse(_ peer: Peer) {
        refused.insert(peer)
        proven.remove(peer.service)
    }

    /// Replaces the list with `services`, the browser's whole current result.
    mutating func update(_ services: [BrowsedService]) -> [PeerChange] {
        var listed = Set<Peer>()
        let usable = services.compactMap { service -> Peer? in
            guard let record = ServiceRecord(txt: service.txt), record.id != ownID else {
                return nil
            }
            let peer = Peer(service: service.service, record: record)
            // One instance on two interfaces comes twice.
            return listed.insert(peer).inserted ? peer : nil
        }
        // A verdict lasts while its instance stays on the list.
        proven.formIntersection(listed.map(\.service))
        refused.formIntersection(listed)

        // Paired first, then known peers, so a flood of new ones cannot push a device off the
        // list. Among instances of one id, the one named for the id and then a proven one go
        // before the name order.
        let (preferred, known, proven, refused) = (
            self.preferred, self.peers, self.proven, self.refused
        )
        let rank = { (peer: Peer) -> Int in
            (preferred.contains(peer.record.id) ? 0 : 8)
                + (known[peer.record.id] != nil ? 0 : 4)
                + (peer.isNamedForID ? 0 : 2)
                + (proven.contains(peer.service) ? 0 : 1)
        }
        let ordered = usable.filter { !refused.contains($0) }.sorted { first, second in
            let ranks = (rank(first), rank(second))
            if ranks.0 != ranks.1 { return ranks.0 < ranks.1 }
            return first.service.name < second.service.name
        }
        var lists: [String: [Peer]] = [:]
        for peer in ordered {
            let id = peer.record.id
            if let list = lists[id] {
                if list.count < Self.instanceLimit {
                    lists[id] = list + [peer]
                }
            } else if lists.count < Self.limit {
                lists[id] = [peer]
            }
        }
        let found = lists.compactMapValues(\.first)

        var changes: [PeerChange] = []
        for id in Set(peers.keys).union(found.keys).sorted() {
            switch (peers[id], found[id]) {
            case (nil, let new?): changes.append(.added(new))
            case (let old?, nil): changes.append(.removed(old))
            case (let old?, let new?) where old != new: changes.append(.changed(new))
            default: break
            }
        }
        peers = found
        candidates = lists
        return changes
    }
}
