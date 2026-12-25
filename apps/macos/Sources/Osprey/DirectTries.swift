import Foundation

/// Where each paired device was last found, by device id, in `addresses.json` in the app's data
/// folder: the twin of `osprey-core::discovery::KnownAddresses` on Windows, with the same file. An
/// address is no secret and the core's peer list stays as it is, so it lives in a file of its
/// own, never in `peers.json` or the Keychain.
///
/// A missing file means no addresses. A file that is there but cannot be read, or holds anything
/// else, is never overwritten: `load` then keeps the addresses in memory only. Each change goes
/// to a temporary file that replaces the old one.
struct KnownAddresses: Equatable {
    struct Address: Codable, Equatable {
        let host: String
        let port: UInt16

        /// The rules of `discovery::Target::new`: what a look-up could use.
        var isUsable: Bool {
            !host.isEmpty && host.utf8.count <= 255
                && !host.unicodeScalars.contains { $0.properties.generalCategory == .control }
                && port != 0
        }
    }

    struct Unusable: Error {
        let reason: String
    }

    private struct File: Codable {
        let version: Int
        let addresses: [String: Address]
    }

    static let fileName = "addresses.json"
    static let version = 1

    /// Nil keeps the addresses in memory only.
    let url: URL?
    private(set) var addresses: [String: Address] = [:]

    /// In memory only.
    init() {
        url = nil
    }

    /// Throws for a file that is there but is not one this app wrote.
    init(opening url: URL) throws {
        self.url = url
        let data: Data
        do {
            data = try Data(contentsOf: url)
        } catch {
            guard Self.isMissing(error) else { throw error }
            return
        }
        let file = try JSONDecoder().decode(File.self, from: data)
        guard file.version == Self.version else {
            throw Unusable(reason: "unsupported address file version \(file.version)")
        }
        for (deviceID, address) in file.addresses {
            guard Self.isDeviceID(deviceID), address.isUsable else {
                throw Unusable(reason: "invalid address entry")
            }
        }
        addresses = file.addresses
    }

    /// The file's addresses, or none kept in memory only when it cannot be read, so a file this
    /// app cannot read is left as it is.
    static func load(_ url: URL) -> KnownAddresses {
        (try? KnownAddresses(opening: url)) ?? KnownAddresses()
    }

    func address(of deviceID: String) -> Address? {
        addresses[deviceID]
    }

    /// Saves `address` for `deviceID`, and writes only on a change.
    mutating func remember(_ deviceID: String, at address: Address) throws {
        guard Self.isDeviceID(deviceID), address.isUsable else {
            throw Unusable(reason: "invalid address entry")
        }
        guard addresses[deviceID] != address else { return }
        var next = addresses
        next[deviceID] = address
        try persist(next)
        addresses = next
    }

    /// Keeps only the devices in `paired`, so an address leaves with its pairing.
    mutating func retain(_ paired: Set<String>) throws {
        guard addresses.keys.contains(where: { !paired.contains($0) }) else { return }
        let next = addresses.filter { paired.contains($0.key) }
        try persist(next)
        addresses = next
    }

    /// 64 lower case hex characters, the SHA-256 of a certificate.
    static func isDeviceID(_ text: String) -> Bool {
        text.utf8.count == 64
            && text.utf8.allSatisfy { (48...57).contains($0) || (97...102).contains($0) }
    }

    private func persist(_ next: [String: Address]) throws {
        guard let url else { return }
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        var data = try encoder.encode(File(version: Self.version, addresses: next))
        data.append(0x0A)
        try FileManager.default.createDirectory(
            at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try data.write(to: url, options: .atomic)
    }

    private static func isMissing(_ error: Error) -> Bool {
        let error = error as NSError
        return (error.domain == NSCocoaErrorDomain && error.code == NSFileReadNoSuchFileError)
            || (error.domain == NSPOSIXErrorDomain && error.code == Int(ENOENT))
    }
}

/// Paired devices that no proven browsed instance stands for, tried at their last known address
/// each time the panel opens: the rules of `osprey-core::discovery::Directory` on Windows.
///
/// A record costs nothing to fake, so a stranger can hold a paired device's exact instance name,
/// which DNS-SD then takes from the device and renames it, and point it at nothing. Its look-up
/// fails as a firewall prompt would, which refuses nothing, so the browse alone keeps the device
/// out of sight. Only the whole device id makes a direct answer the paired device. A browsed
/// proof takes over the row, and a failed direct try drops only a direct row. Nothing here runs
/// on a timer.
struct DirectTries {
    typealias Target = ServiceResolver.Target

    /// One direct try: the advertised id it is for, and where.
    struct Try: Equatable {
        let id: String
        let target: Target
    }

    /// What a direct look-up found.
    struct Found: Equatable {
        let info: DeviceInfo
        let target: Target
    }

    /// What an answer did to the direct rows.
    enum Outcome: Equatable {
        /// The paired device answered at its last known address, and has its row.
        case found
        /// Its direct row went.
        case lost
        case unchanged
    }

    /// The full device id of each paired device, by advertised id.
    private(set) var paired: [String: String] = [:]
    private(set) var known: KnownAddresses
    /// The direct look-ups running, by look-up id. One per device at a time, apart from its
    /// browsed one, which a fake's retries can hold for most of the time.
    private var running: [UInt64: Try] = [:]
    /// What the direct tries found, by advertised id.
    private(set) var rows: [String: Found] = [:]

    init(known: KnownAddresses = KnownAddresses()) {
        self.known = known
    }

    /// The paired devices, from `osprey_list_peers`. A device that is no longer paired loses its
    /// last known address and its direct row. True when the rows changed.
    mutating func setPaired(_ devices: [PairedDevice]) -> Bool {
        paired = Dictionary(
            devices.map { ($0.advertisedID, $0.deviceID) }, uniquingKeysWith: { first, _ in first })
        // An address is a convenience: a failed write leaves the old file, which the next change
        // tries again.
        try? known.retain(Set(paired.values))
        let before = rows.count
        rows = rows.filter { paired[$0.key] == $0.value.info.deviceID }
        return rows.count != before
    }

    /// True when a browsed look-up proved the device behind `id`, and for a paired id that it is
    /// the paired device, by its whole device id. `browsed` is what the browsed look-ups named.
    func proven(_ id: String, browsed: [String: DeviceInfo]) -> Bool {
        guard let info = browsed[id] else { return false }
        return paired[id].map { $0 == info.deviceID } ?? true
    }

    /// The panel opened: each paired device that no proven browsed instance stands for, with a
    /// last known address and no direct try running, gets one there.
    func due(browsed: [String: DeviceInfo]) -> [Try] {
        paired.keys.sorted().compactMap { id in
            guard !proven(id, browsed: browsed), !isRunning(id), let deviceID = paired[id],
                let address = known.address(of: deviceID)
            else { return nil }
            return Try(id: id, target: Target(host: address.host, port: address.port))
        }
    }

    func isRunning(_ id: String) -> Bool {
        running.values.contains { $0.id == id }
    }

    mutating func started(_ lookUp: UInt64, _ attempt: Try) {
        running[lookUp] = attempt
    }

    /// A `looked_up` for `lookUp`. Nil when it is no direct try.
    mutating func answered(
        _ lookUp: UInt64, with info: DeviceInfo, browsed: [String: DeviceInfo]
    ) -> Outcome? {
        guard let attempt = running.removeValue(forKey: lookUp) else { return nil }
        let id = attempt.id
        // Only the whole device id makes the last known address the paired device, and a browsed
        // instance that a look-up proved stands for it already.
        guard info.trust == "paired", paired[id] == info.deviceID, !proven(id, browsed: browsed)
        else {
            // Whatever answers there now, it is not the paired device.
            return rows.removeValue(forKey: id) == nil ? .unchanged : .lost
        }
        let found = Found(info: info, target: attempt.target)
        guard rows[id] != found else { return .unchanged }
        rows[id] = found
        return .found
    }

    /// A `look_up_failed` for `lookUp`: the device is not at its last known address now, so its
    /// direct row goes, and nothing tries again before the panel next opens. Nil when it is no
    /// direct try.
    mutating func failed(_ lookUp: UInt64) -> Outcome? {
        guard let attempt = running.removeValue(forKey: lookUp) else { return nil }
        return rows.removeValue(forKey: attempt.id) == nil ? .unchanged : .lost
    }

    /// A browsed look-up named the device behind `id`, reached at `target`. A proof of the
    /// paired device takes the place of its direct row, and with this device's own record of the
    /// pairing it keeps the address. A different device under the same advertised id proves
    /// nothing and changes nothing here.
    mutating func browsed(_ id: String, named info: DeviceInfo, at target: Target) {
        guard let deviceID = paired[id], deviceID == info.deviceID else { return }
        rows[id] = nil
        guard info.trust == "paired" else { return }
        try? known.remember(deviceID, at: KnownAddresses.Address(host: target.host, port: target.port))
    }
}
