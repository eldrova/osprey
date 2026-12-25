import Foundation
import Testing

@testable import Osprey

nonisolated private let idA = "0123456789abcdef"
nonisolated private let idB = "fedcba9876543210"
nonisolated private let deviceA = idA + String(repeating: "1", count: 48)
nonisolated private let deviceB = idB + String(repeating: "2", count: 48)
/// The same advertised id as A, with another certificate: the prefix alone would pass it.
nonisolated private let impostorA = idA + String(repeating: "3", count: 48)

private func info(_ deviceID: String, trust: String = "paired", name: String = "PC") -> DeviceInfo {
    DeviceInfo(
        deviceID: deviceID, name: name, model: "Model", os: "windows", trust: trust, heif: false,
        accepting: true)
}

private func pairedDevice(_ deviceID: String) -> PairedDevice {
    PairedDevice(deviceID: deviceID, name: "PC", os: "windows", autoAccept: false)
}

private func target(_ host: String, _ port: UInt16) -> ServiceResolver.Target {
    ServiceResolver.Target(host: host, port: port)
}

private func target(_ port: UInt16) -> ServiceResolver.Target {
    target("pc.local.", port)
}

private func address(_ host: String, _ port: UInt16) -> KnownAddresses.Address {
    KnownAddresses.Address(host: host, port: port)
}

private func address(_ port: UInt16) -> KnownAddresses.Address {
    address("pc.local.", port)
}

extension DirectTries {
    /// Starts the first due try as look-up `lookUp`, as `DeviceDirectory.panelOpened` does.
    fileprivate mutating func startFirst(_ lookUp: UInt64, browsed: [String: DeviceInfo]) throws {
        let attempt = try #require(due(browsed: browsed).first)
        started(lookUp, attempt)
    }
}

/// A folder of its own under the temporary folder, for one test.
private struct AddressScratch {
    let folder: URL

    init() throws {
        folder = FileManager.default.temporaryDirectory
            .appending(path: "osprey-direct-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
    }

    var file: URL {
        folder.appending(path: KnownAddresses.fileName)
    }

    func remove() {
        try? FileManager.default.removeItem(at: folder)
    }
}

@Suite struct DirectTriesTests {
    @Test func `a paired device is tried once per open at its last known address`() throws {
        let scratch = try AddressScratch()
        defer { scratch.remove() }
        var tries = DirectTries(known: try KnownAddresses(opening: scratch.file))
        _ = tries.setPaired([pairedDevice(deviceA)])
        #expect(tries.due(browsed: [:]).isEmpty, "no address known yet")

        // Found through the browse once: the look-up proves it and its address is kept.
        tries.browsed(idA, named: info(deviceA), at: target(7000))
        let reopened = try KnownAddresses(opening: scratch.file)
        #expect(reopened.address(of: deviceA) == address(7000))
        #expect(tries.due(browsed: [idA: info(deviceA)]).isEmpty, "a browsed peer needs no direct try")

        // The browse loses it, or a fake takes its place: the next open tries the last address.
        let due = tries.due(browsed: [:])
        #expect(due == [DirectTries.Try(id: idA, target: target(7000))])
        tries.started(1, due[0])
        #expect(tries.due(browsed: [:]).isEmpty, "one at a time")
        let outcome1 = tries.answered(1, with: info(deviceA), browsed: [:])
        #expect(outcome1 == .found)
        #expect(tries.rows[idA] == DirectTries.Found(info: info(deviceA), target: target(7000)))

        // Each open checks it again, and a failure takes the row away.
        let again = tries.due(browsed: [:])
        #expect(again.count == 1)
        tries.started(2, again[0])
        let outcome2 = tries.failed(2)
        #expect(outcome2 == .lost)
        #expect(tries.rows.isEmpty)
        let outcome3 = tries.failed(2)
        #expect(outcome3 == nil, "an answer counts once")
    }

    @Test func `a direct answer from another device is dropped`() throws {
        var known = KnownAddresses()
        try known.remember(deviceA, at: address("10.0.0.9", 9))
        var tries = DirectTries(known: known)
        _ = tries.setPaired([pairedDevice(deviceA)])
        try tries.startFirst(1, browsed: [:])
        let outcome1 = tries.answered(1, with: info(impostorA, trust: "unpaired"), browsed: [:])
        #expect(outcome1 == .unchanged)
        #expect(tries.rows.isEmpty)

        // A row found there earlier goes when something else answers there now.
        try tries.startFirst(2, browsed: [:])
        let outcome2 = tries.answered(2, with: info(deviceA), browsed: [:])
        #expect(outcome2 == .found)
        try tries.startFirst(3, browsed: [:])
        let outcome3 = tries.answered(3, with: info(impostorA, trust: "unpaired"), browsed: [:])
        #expect(outcome3 == .lost)
        #expect(tries.rows.isEmpty)
    }

    @Test func `a direct answer needs this device's own record of the pairing`() throws {
        var known = KnownAddresses()
        try known.remember(deviceA, at: address(9))
        var tries = DirectTries(known: known)
        _ = tries.setPaired([pairedDevice(deviceA)])
        try tries.startFirst(1, browsed: [:])
        let outcome1 = tries.answered(1, with: info(deviceA, trust: "unpaired"), browsed: [:])
        #expect(outcome1 == .unchanged)
        #expect(tries.rows.isEmpty)
    }

    @Test func `a look-up that is no direct try is left to the browse`() {
        var tries = DirectTries()
        let outcome1 = tries.answered(7, with: info(deviceA), browsed: [:])
        #expect(outcome1 == nil)
        let outcome2 = tries.failed(7)
        #expect(outcome2 == nil)
    }

    @Test func `unpairing drops the address and the direct row`() throws {
        let scratch = try AddressScratch()
        defer { scratch.remove() }
        var known = try KnownAddresses(opening: scratch.file)
        try known.remember(deviceA, at: address("10.0.0.9", 9))
        try known.remember(deviceB, at: address("10.0.0.8", 8))
        var tries = DirectTries(known: known)
        let outcome1 = tries.setPaired([pairedDevice(deviceA), pairedDevice(deviceB)])
        #expect(!outcome1)
        let due = tries.due(browsed: [:])
        #expect(due.map(\.id) == [idA, idB])
        tries.started(1, due[0])
        tries.started(2, due[1])
        let outcome2 = tries.answered(1, with: info(deviceA), browsed: [:])
        #expect(outcome2 == .found)

        let outcome3 = tries.setPaired([pairedDevice(deviceB)])
        #expect(outcome3, "the direct row went")
        #expect(tries.rows.isEmpty)
        let reopened = try KnownAddresses(opening: scratch.file)
        #expect(reopened.address(of: deviceA) == nil)
        #expect(reopened.address(of: deviceB) == address("10.0.0.8", 8))

        // An answer that comes after its device was removed finds no pairing.
        _ = tries.setPaired([])
        let outcome4 = tries.answered(2, with: info(deviceB), browsed: [:])
        #expect(outcome4 == .unchanged)
        #expect(tries.rows.isEmpty)
        #expect(try KnownAddresses(opening: scratch.file).addresses.isEmpty)
    }

    @Test func `an unpaired answer records no address`() {
        var tries = DirectTries()
        tries.browsed(idA, named: info(deviceA, trust: "unpaired"), at: target(1))
        #expect(tries.known.addresses.isEmpty)

        // This device's record says paired, but its list does not have the device.
        tries.browsed(idA, named: info(deviceA), at: target(2))
        #expect(tries.known.addresses.isEmpty)

        // Paired, but the answer's whole device id is another device's.
        _ = tries.setPaired([pairedDevice(deviceA)])
        tries.browsed(idA, named: info(impostorA), at: target(3))
        #expect(tries.known.addresses.isEmpty)
        tries.browsed(idA, named: info(deviceA, trust: "unpaired"), at: target(4))
        #expect(tries.known.addresses.isEmpty)
        tries.browsed(idA, named: info(deviceA), at: target(5))
        #expect(tries.known.addresses == [deviceA: address(5)])
    }

    @Test func `a browse that proves a direct device takes over its row`() throws {
        var known = KnownAddresses()
        try known.remember(deviceA, at: address("10.0.0.9", 9))
        var tries = DirectTries(known: known)
        _ = tries.setPaired([pairedDevice(deviceA)])
        try tries.startFirst(1, browsed: [:])
        let outcome1 = tries.answered(1, with: info(deviceA), browsed: [:])
        #expect(outcome1 == .found)
        #expect(tries.rows[idA]?.target.port == 9)

        tries.browsed(idA, named: info(deviceA), at: target(7000))
        #expect(tries.rows.isEmpty, "the browsed row stands for it now")
        #expect(tries.known.address(of: deviceA) == address(7000))
        #expect(tries.due(browsed: [idA: info(deviceA)]).isEmpty, "a proven record needs no direct try")
    }

    @Test func `a direct answer after a browsed proof is dropped`() throws {
        var known = KnownAddresses()
        try known.remember(deviceA, at: address(9))
        var tries = DirectTries(known: known)
        _ = tries.setPaired([pairedDevice(deviceA)])
        try tries.startFirst(1, browsed: [:])
        let browsed = [idA: info(deviceA)]
        tries.browsed(idA, named: info(deviceA), at: target(7000))
        let outcome1 = tries.answered(1, with: info(deviceA), browsed: browsed)
        #expect(outcome1 == .unchanged)
        #expect(tries.rows.isEmpty)
    }

    @Test func `another device under the same advertised id proves nothing`() throws {
        var known = KnownAddresses()
        try known.remember(deviceA, at: address(9))
        var tries = DirectTries(known: known)
        _ = tries.setPaired([pairedDevice(deviceA)])
        let browsed = [idA: info(impostorA, trust: "unpaired")]
        #expect(!tries.proven(idA, browsed: browsed))
        try tries.startFirst(1, browsed: browsed)
        let outcome1 = tries.answered(1, with: info(deviceA), browsed: browsed)
        #expect(outcome1 == .found)
        tries.browsed(idA, named: info(impostorA, trust: "unpaired"), at: target(6000))
        #expect(tries.rows[idA]?.target.port == 9, "the direct row stays")
        #expect(tries.known.address(of: deviceA) == address(9))
    }

    @Test func `a stranger's record with a paired id does not stop the direct try`() throws {
        var known = KnownAddresses()
        try known.remember(deviceA, at: address("10.0.0.9", 9))
        var tries = DirectTries(known: known)
        _ = tries.setPaired([pairedDevice(deviceA)])
        // A stranger holds the paired device's exact instance name and points it at nothing, so
        // its look-up fails with "connection" and names nothing. The real device was renamed.
        let fake = Peer(
            service: ServiceName(name: idA, type: ServiceType.name, domain: "local."),
            record: ServiceRecord(id: idA, visibility: .paired))
        #expect(Device.list(peers: [idA: fake], names: [:]).isEmpty, "the browse alone hides it")
        let attempt = try #require(tries.due(browsed: [:]).first)
        #expect(attempt.target == target("10.0.0.9", 9))
        tries.started(1, attempt)
        let outcome1 = tries.answered(1, with: info(deviceA), browsed: [:])
        #expect(outcome1 == .found)
        let rows = Device.list(
            peers: [idA: fake], names: [:], direct: tries.rows.mapValues(\.info))
        #expect(rows.map(\.id) == [idA])
        #expect(rows.first?.status == .paired)
    }

    @Test func `a direct try runs beside a browsed one but never twice`() throws {
        var known = KnownAddresses()
        try known.remember(deviceA, at: address(9))
        try known.remember(deviceB, at: address(8))
        var tries = DirectTries(known: known)
        _ = tries.setPaired([pairedDevice(deviceA), pairedDevice(deviceB)])
        // A browsed look-up of A may be running; nothing here waits for it.
        let due = tries.due(browsed: [:])
        #expect(due.map(\.id) == [idA, idB])
        tries.started(1, due[0])
        #expect(tries.isRunning(idA))
        #expect(tries.due(browsed: [:]).map(\.id) == [idB])
        #expect(!tries.isRunning(idB))
    }
}

@Suite struct DirectRowTests {
    @Test func `a direct row lists only a paired device`() {
        #expect(Device(id: idA, info: info(deviceA))?.status == .paired)
        #expect(Device(id: idA, info: info(deviceA, trust: "unpaired")) == nil)
    }

    @Test func `a direct row takes the place of a browsed one of its id`() {
        let peer = Peer(
            service: ServiceName(name: idA, type: ServiceType.name, domain: "local."),
            record: ServiceRecord(id: idA, visibility: .everyone))
        let rows = Device.list(
            peers: [idA: peer], names: [idA: info(impostorA, trust: "unpaired", name: "Fake")],
            direct: [idA: info(deviceA, name: "Real")])
        #expect(rows.map(\.name.plain) == ["Real"])
    }
}

@Suite struct KnownAddressesTests {
    @Test func `a missing file is no addresses, and a change writes the Windows layout`() throws {
        let scratch = try AddressScratch()
        defer { scratch.remove() }
        var known = try KnownAddresses(opening: scratch.file)
        #expect(known.addresses.isEmpty)
        #expect(!FileManager.default.fileExists(atPath: scratch.file.path), "opening writes nothing")
        try known.remember(deviceA, at: address("pc.local.", 7000))
        #expect(try KnownAddresses(opening: scratch.file) == known)

        let json = try JSONSerialization.jsonObject(with: Data(contentsOf: scratch.file))
        let file = try #require(json as? [String: Any])
        #expect(Set(file.keys) == ["version", "addresses"])
        #expect(file["version"] as? Int == 1)
        let entries = try #require(file["addresses"] as? [String: [String: Any]])
        #expect(Set(entries.keys) == [deviceA])
        #expect(entries[deviceA]?["host"] as? String == "pc.local.")
        #expect(entries[deviceA]?["port"] as? Int == 7000)
    }

    @Test func `the same address writes nothing`() throws {
        let scratch = try AddressScratch()
        defer { scratch.remove() }
        var known = try KnownAddresses(opening: scratch.file)
        try known.remember(deviceA, at: address(7000))
        try FileManager.default.removeItem(at: scratch.file)
        try known.remember(deviceA, at: address(7000))
        #expect(!FileManager.default.fileExists(atPath: scratch.file.path))
        try known.retain([deviceA])
        #expect(!FileManager.default.fileExists(atPath: scratch.file.path))
        try known.remember(deviceA, at: address(7001))
        #expect(try KnownAddresses(opening: scratch.file).address(of: deviceA) == address(7001))
    }

    @Test func `retain keeps only paired devices`() throws {
        let scratch = try AddressScratch()
        defer { scratch.remove() }
        var known = try KnownAddresses(opening: scratch.file)
        try known.remember(deviceA, at: address(1))
        try known.remember(deviceB, at: address(2))
        try known.retain([deviceB])
        #expect(try KnownAddresses(opening: scratch.file).addresses == [deviceB: address(2)])
        try known.retain([])
        #expect(try KnownAddresses(opening: scratch.file).addresses.isEmpty)
    }

    @Test(arguments: [
        "{",
        "",
        "[]",
        #"{"version":2,"addresses":{}}"#,
        #"{"addresses":{}}"#,
        #"{"version":1,"addresses":{"0123456789abcdef":{"host":"pc.local.","port":1}}}"#,
        #"{"version":1,"addresses":{"\#(deviceA.uppercased())":{"host":"pc.local.","port":1}}}"#,
        #"{"version":1,"addresses":{"\#(deviceA)":{"host":"","port":1}}}"#,
        #"{"version":1,"addresses":{"\#(deviceA)":{"host":"pc\nlocal","port":1}}}"#,
        #"{"version":1,"addresses":{"\#(deviceA)":{"host":"\#(String(repeating: "a", count: 256))","port":1}}}"#,
        #"{"version":1,"addresses":{"\#(deviceA)":{"host":"pc.local.","port":0}}}"#,
        #"{"version":1,"addresses":{"\#(deviceA)":{"host":"pc.local.","port":70000}}}"#,
        #"{"version":1,"addresses":{"\#(deviceA)":{"host":"pc.local."}}}"#,
    ])
    func `a file this app cannot read is never overwritten`(text: String) throws {
        let scratch = try AddressScratch()
        defer { scratch.remove() }
        try Data(text.utf8).write(to: scratch.file)
        #expect(throws: (any Error).self) { try KnownAddresses(opening: scratch.file) }
        var known = KnownAddresses.load(scratch.file)
        #expect(known.url == nil, "kept in memory only")
        try known.remember(deviceA, at: address(7000))
        #expect(known.address(of: deviceA) == address(7000))
        try known.retain([])
        #expect(try Data(contentsOf: scratch.file) == Data(text.utf8))
    }

    @Test func `a missing file loads as an empty file of its own`() throws {
        let scratch = try AddressScratch()
        defer { scratch.remove() }
        var known = KnownAddresses.load(scratch.file)
        #expect(known.url == scratch.file)
        try known.remember(deviceA, at: address(7000))
        #expect(try KnownAddresses(opening: scratch.file).address(of: deviceA) == address(7000))
    }

    @Test(arguments: [
        (idA, "pc.local.", UInt16(1)),
        (deviceA.uppercased(), "pc.local.", UInt16(1)),
        (deviceA, "", UInt16(1)),
        (deviceA, "pc\u{7}local", UInt16(1)),
        (deviceA, "pc.local.", UInt16(0)),
    ])
    func `an unusable entry is refused`(deviceID: String, host: String, port: UInt16) {
        var known = KnownAddresses()
        var refused = false
        do {
            try known.remember(deviceID, at: address(host, port))
        } catch is KnownAddresses.Unusable {
            refused = true
        } catch {
            Issue.record("another error: \(error)")
        }
        #expect(refused)
        #expect(known.addresses.isEmpty)
    }

    @Test func `the address file lives in the data folder`() {
        let options = AppOptions(dataDir: "/tmp/osprey-a", probeSeconds: 1)
        #expect(AppPaths.addressFile(options: options).path == "/tmp/osprey-a/addresses.json")
        #expect(AppPaths.config(options: options).dataDir == "/tmp/osprey-a")
        let real = AppPaths.addressFile(options: AppOptions())
        #expect(real.path.hasSuffix("/Application Support/Osprey/addresses.json"))
    }
}
