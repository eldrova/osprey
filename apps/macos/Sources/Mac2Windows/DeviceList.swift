import Foundation

/// One row of the panel.
struct Device: Equatable {
    enum Kind: Equatable {
        case desktop
        case laptop

        var icon: Icon {
            switch self {
            case .desktop: return .desktop
            case .laptop: return .laptop
            }
        }
    }

    /// `visible` is an unpaired device in its 10-minute mode.
    enum Status: Equatable {
        case paired
        case visible
    }

    let id: String
    let name: PeerText
    let kind: Kind
    let status: Status

    /// The sketch has a desktop for the Windows PC and a laptop for the Mac.
    init?(peer: Peer, info: DeviceInfo) {
        self.init(id: peer.record.id, info: info, visible: peer.record.visibility == .everyone)
    }

    /// `visible` is what the record says. A row found at a paired device's last known address
    /// has no record to say it, so only a paired device gets one.
    init?(id: String, info: DeviceInfo, visible: Bool = false) {
        let paired = info.trust == "paired"
        // An unpaired device that is not in visible mode cannot be reached, so no row (FR-7).
        guard paired || visible else { return nil }
        self.id = id
        name = [PeerText(info.name), PeerText(info.model)].first { !$0.plain.isEmpty }
            ?? PeerText(String(info.deviceID.prefix(8)))
        kind = info.os == "windows" ? .desktop : .laptop
        status = paired ? .paired : .visible
    }

    init(id: String, name: String, kind: Kind, status: Status) {
        self.id = id
        self.name = PeerText(name)
        self.kind = kind
        self.status = status
    }

    /// The rows for what discovery knows. A peer with no look-up yet has no row, because names
    /// stay off the network (FR-3), so nothing about it can be shown. `direct` is what a look-up
    /// at a paired device's last known address found, which stands only while no browsed
    /// look-up proved that device, so it takes the place of a browsed row of its id. Paired
    /// devices come first, and the order does not depend on the order the devices appeared in.
    static func list(
        peers: [String: Peer], names: [String: DeviceInfo], direct: [String: DeviceInfo] = [:]
    ) -> [Device] {
        let browsed = peers.compactMap { id, peer -> Device? in
            guard direct[id] == nil else { return nil }
            return names[id].flatMap { Device(peer: peer, info: $0) }
        }
        let found = direct.compactMap { id, info -> Device? in Device(id: id, info: info) }
        return (browsed + found).sorted { first, second in
            if first.status != second.status {
                return first.status == .paired
            }
            switch first.name.plain.localizedStandardCompare(second.name.plain) {
            case .orderedAscending: return true
            case .orderedDescending: return false
            case .orderedSame: return first.id < second.id
            }
        }
    }
}
