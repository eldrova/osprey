import Foundation
import Network
import Testing

@testable import Osprey

nonisolated private let idA = "0123456789abcdef"
nonisolated private let idB = "fedcba9876543210"

private func service(_ name: String, id: String, vis: String = "p") -> BrowsedService {
    BrowsedService(
        service: ServiceName(name: name, type: "_osprey._tcp.", domain: "local."),
        txt: ["v": "1", "id": id, "vis": vis])
}

private func peer(_ name: String, id: String, vis: ServiceRecord.Visibility = .paired) -> Peer {
    Peer(
        service: ServiceName(name: name, type: "_osprey._tcp.", domain: "local."),
        record: ServiceRecord(id: id, visibility: vis))
}

@Suite struct ServiceRecordTests {
    @Test func `the record round-trips through TXT bytes`() {
        let record = ServiceRecord(id: idA, visibility: .everyone)
        let parsed = NWTXTRecord(record.txt.data)
        #expect(parsed.dictionary == ["v": "1", "id": idA, "vis": "e"])
        #expect(ServiceRecord(txt: parsed.dictionary) == record)
    }

    @Test func `the TXT record holds only the three keys`() {
        // FR-3: no name, no model, nothing the protocol does not list.
        let keys = ServiceRecord(id: idA, visibility: .paired).txt.dictionary.keys.sorted()
        #expect(keys == ["id", "v", "vis"])
    }

    @Test(arguments: [
        [:],
        ["id": idA, "vis": "p"],
        ["v": "1", "vis": "p"],
        ["v": "1", "id": idA],
        ["v": "", "id": idA, "vis": "p"],
        ["v": "0", "id": idA, "vis": "p"],
        ["v": "-1", "id": idA, "vis": "p"],
        ["v": "+1", "id": idA, "vis": "p"],
        ["v": "1.0", "id": idA, "vis": "p"],
        ["v": "99999999999999999999", "id": idA, "vis": "p"],
        ["v": "١", "id": idA, "vis": "p"],
        ["v": "1", "id": "", "vis": "p"],
        ["v": "1", "id": "0123456789abcde", "vis": "p"],
        ["v": "1", "id": "0123456789abcdef0", "vis": "p"],
        ["v": "1", "id": "0123456789ABCDEF", "vis": "p"],
        ["v": "1", "id": "0123456789abcdeg", "vis": "p"],
        ["v": "1", "id": "٠١٢٣٤٥٦٧٨٩abcdef", "vis": "p"],
        ["v": "1", "id": idA, "vis": ""],
        ["v": "1", "id": idA, "vis": "x"],
        ["v": "1", "id": idA, "vis": "E"],
    ])
    func `a bad record is not a peer`(txt: [String: String]) {
        #expect(ServiceRecord(txt: txt) == nil)
    }

    @Test func `a later version still parses, so the core can say it differs`() {
        #expect(ServiceRecord(txt: ["v": "2", "id": idA, "vis": "p"])?.version == 2)
    }
}

@Suite struct PeerTableTests {
    @Test func `a new service adds a peer`() {
        var table = PeerTable(ownID: idA)
        #expect(table.update([service("b", id: idB)]) == [.added(peer("b", id: idB))])
        #expect(table.peers[idB] == peer("b", id: idB))
    }

    @Test func `the same list changes nothing`() {
        var table = PeerTable(ownID: idA)
        _ = table.update([service("b", id: idB)])
        #expect(table.update([service("b", id: idB)]).isEmpty)
    }

    @Test func `a service that goes removes the peer`() {
        var table = PeerTable(ownID: idA)
        _ = table.update([service("b", id: idB)])
        #expect(table.update([]) == [.removed(peer("b", id: idB))])
        #expect(table.peers.isEmpty)
    }

    @Test func `a new visibility changes the peer`() {
        var table = PeerTable(ownID: idA)
        _ = table.update([service("b", id: idB)])
        #expect(
            table.update([service("b", id: idB, vis: "e")])
                == [.changed(peer("b", id: idB, vis: .everyone))])
    }

    @Test func `this device never lists itself`() {
        var table = PeerTable(ownID: idA)
        #expect(table.update([service("a", id: idA)]).isEmpty)
    }

    @Test func `a bad record is skipped and the good one stays`() {
        var table = PeerTable(ownID: idA)
        let bad = BrowsedService(service: service("x", id: idB).service, txt: ["v": "1"])
        #expect(table.update([bad, service("b", id: idB)]) == [.added(peer("b", id: idB))])
    }

    @Test func `one id on two services is one peer until the last one goes`() {
        var table = PeerTable(ownID: idA)
        let first = service("b", id: idB)
        let second = service("c", id: idB)
        #expect(table.update([first, second]) == [.added(peer("b", id: idB))])
        #expect(table.update([second]) == [.changed(peer("c", id: idB))])
        #expect(table.update([]) == [.removed(peer("c", id: idB))])
    }

    @Test func `a flood stops at the limit and a known peer keeps its place`() {
        var table = PeerTable(ownID: idA)
        let known = service("zz-known", id: idB)
        _ = table.update([known])
        let flood = (0..<200).map { index in
            service(String(format: "a%04d", index), id: String(format: "%016x", index))
        }
        _ = table.update(flood + [known])
        #expect(table.peers.count == PeerTable.limit)
        #expect(table.peers[idB] != nil)
    }
}

/// Several instances of one id: anyone can advertise a record with a paired device's id, which
/// every device broadcasts, so a fake must not be able to take the device's place.
@Suite struct InstanceOrderTests {
    private func head(_ table: PeerTable) -> String? {
        table.peers[idB]?.service.name
    }

    @Test func `a fake with a paired id and a name that sorts first does not hide the device`() {
        var table = PeerTable(ownID: idA)
        table.preferred = [idB]
        let changes = table.update([service("!", id: idB), service(idB, id: idB)])
        #expect(changes == [.added(peer(idB, id: idB))])
        // Nor does one that comes after the device, which a change would look up.
        #expect(table.update([service("!", id: idB), service(idB, id: idB), service(" ", id: idB)])
            .isEmpty)
        #expect(head(table) == idB)
    }

    @Test func `a name that differs only in case is not named for the id`() {
        var table = PeerTable(ownID: idA)
        _ = table.update([service(idB.uppercased(), id: idB), service(idB, id: idB)])
        #expect(head(table) == idB)
    }

    @Test func `after a refusal the next instance takes the place, and the last one takes the id`() {
        var table = PeerTable(ownID: idA)
        // The device was renamed for a conflict, so nothing is named for the id.
        let services = [
            service("\(idB) (2)", id: idB), service("#", id: idB), service("!", id: idB),
        ]
        #expect(table.update(services) == [.added(peer("!", id: idB))])

        table.refuse(peer("!", id: idB))
        #expect(table.update(services) == [.changed(peer("#", id: idB))])
        table.refuse(peer("#", id: idB))
        #expect(table.update(services) == [.changed(peer("\(idB) (2)", id: idB))])
        // The same list again tries nothing refused.
        #expect(table.update(services).isEmpty)

        table.refuse(peer("\(idB) (2)", id: idB))
        #expect(table.update(services) == [.removed(peer("\(idB) (2)", id: idB))])
        #expect(table.peers.isEmpty)
    }

    @Test func `a refused name for the id gives way too`() {
        var table = PeerTable(ownID: idA)
        // Someone else holds the name, so DNS-SD renamed the device.
        let services = [service(idB, id: idB), service("\(idB) (2)", id: idB)]
        _ = table.update(services)
        #expect(head(table) == idB)
        table.refuse(peer(idB, id: idB))
        #expect(table.update(services) == [.changed(peer("\(idB) (2)", id: idB))])
    }

    @Test func `a proven instance wins over an unproven one, and the name for the id over both`() {
        var table = PeerTable(ownID: idA)
        _ = table.update([service("m", id: idB)])
        table.prove(peer("m", id: idB).service)
        #expect(table.update([service("a", id: idB), service("m", id: idB)]).isEmpty)
        #expect(head(table) == "m")

        // A new `vis` keeps the proof, which belongs to the instance.
        let visible = [service("a", id: idB), service("m", id: idB, vis: "e")]
        #expect(table.update(visible) == [.changed(peer("m", id: idB, vis: .everyone))])

        #expect(
            table.update(visible + [service(idB, id: idB)]) == [.changed(peer(idB, id: idB))])
    }

    @Test func `without a proof the name order decides`() {
        var table = PeerTable(ownID: idA)
        _ = table.update([service("m", id: idB)])
        #expect(
            table.update([service("a", id: idB), service("m", id: idB)])
                == [.changed(peer("a", id: idB))])
    }

    @Test func `a refusal ends the proof, and a later success proves again`() {
        var table = PeerTable(ownID: idA)
        let services = [service("a", id: idB), service("m", id: idB)]
        _ = table.update(services)
        table.prove(peer("m", id: idB).service)
        #expect(table.update(services) == [.changed(peer("m", id: idB))])

        table.refuse(peer("m", id: idB))
        #expect(table.update(services) == [.changed(peer("a", id: idB))])

        table.prove(peer("m", id: idB).service)
        #expect(table.update(services) == [.changed(peer("m", id: idB))])
    }

    @Test func `a refusal lasts only while that record stays on the list`() {
        var table = PeerTable(ownID: idA)
        let services = [service("!", id: idB), service("z", id: idB)]
        _ = table.update(services)
        table.refuse(peer("!", id: idB))
        #expect(table.update(services) == [.changed(peer("z", id: idB))])

        // A changed record gets a new look-up.
        let changed = [service("!", id: idB, vis: "e"), service("z", id: idB)]
        #expect(table.update(changed) == [.changed(peer("!", id: idB, vis: .everyone))])

        // So does a return to the list.
        table.refuse(peer("!", id: idB, vis: .everyone))
        _ = table.update(changed)
        _ = table.update([service("z", id: idB)])
        #expect(table.update(changed) == [.changed(peer("!", id: idB, vis: .everyone))])
    }

    @Test func `an id keeps at most its limit of instances, and the next comes in for a refused one`() {
        var table = PeerTable(ownID: idA)
        let names = (0..<10).map { String(format: "x%02d", $0) }
        let services = names.map { service($0, id: idB) } + [service(idB, id: idB)]
        _ = table.update(services)
        let kept = table.candidates(of: idB).map(\.service.name)
        #expect(kept.count == PeerTable.instanceLimit)
        #expect(kept == [idB] + names.prefix(PeerTable.instanceLimit - 1))

        table.refuse(peer(idB, id: idB))
        table.refuse(peer("x00", id: idB))
        #expect(table.update(services) == [.changed(peer("x01", id: idB))])
        #expect(
            table.candidates(of: idB).map(\.service.name)
                == Array(names[1...PeerTable.instanceLimit]))
    }

    @Test func `the limit counts devices, not instances`() {
        var table = PeerTable(ownID: idA)
        let services = (0..<(PeerTable.limit + 5)).flatMap { index in
            let id = String(format: "%016x", index)
            return [service("a\(index)", id: id), service("b\(index)", id: id)]
        }
        _ = table.update(services)
        #expect(table.peers.count == PeerTable.limit)
        #expect(table.peers.keys.allSatisfy { table.candidates(of: $0).count == 2 })
    }

    @Test func `the same instance on two interfaces is one candidate`() {
        var table = PeerTable(ownID: idA)
        _ = table.update([service("b", id: idB), service("b", id: idB)])
        #expect(table.candidates(of: idB) == [peer("b", id: idB)])
    }
}

@Suite struct LookUpRetryTests {
    @Test(arguments: ["connection", "resolve", "refused"])
    func `a failure that can pass gets another try`(reason: String) {
        var retries = LookUpRetries()
        let again = retries.failed("a", reason: reason)
        #expect(again)
    }

    @Test(arguments: ["identity", "version", "tls", "protocol", "cancelled", "internal"])
    func `a peer that answered wrongly gets no other`(reason: String) {
        var retries = LookUpRetries()
        let again = retries.failed("a", reason: reason)
        #expect(!again)
    }

    @Test func `the tries end, and a new record starts them again`() {
        var retries = LookUpRetries()
        let tries = (1...LookUpRetries.limit).map { _ in retries.failed("a", reason: "connection") }
        #expect(tries.filter { $0 }.count == LookUpRetries.limit - 1)
        #expect(tries.last == false)
        let other = retries.failed("b", reason: "connection")
        #expect(other)
        retries.clear("a")
        let fresh = retries.failed("a", reason: "connection")
        #expect(fresh)
    }
}

@Suite struct CoreMessageTests {
    @Test func `a look-up request has the names the core takes`() throws {
        let request = LookUpRequest(host: "mac.local.", port: 7, advertisedID: idA)
        let object = try JSONSerialization.jsonObject(with: JSONEncoder().encode(request))
        let fields = try #require(object as? [String: Any])
        #expect(fields["host"] as? String == "mac.local.")
        #expect(fields["port"] as? Int == 7)
        #expect(fields["advertised_id"] as? String == idA)
        #expect(fields.count == 3)
    }

    @Test func `the config has the names the core takes`() throws {
        let config = CoreConfig(
            name: "n", model: "m", dataDir: "/d", destination: "/e", heif: true)
        let object = try JSONSerialization.jsonObject(with: JSONEncoder().encode(config))
        let fields = try #require(object as? [String: Any])
        #expect(fields.keys.sorted() == ["data_dir", "destination", "heif", "image", "model", "name"])
        #expect(fields["image"] as? Bool == true)
        #expect(fields["heif"] as? Bool == true)
    }

    @Test func `a looked_up event decodes`() {
        let json = """
            {"event":"looked_up","id":4,"device_id":"ab","name":"PC","model":"M","os":"windows",\
            "trust":"unpaired","heif":true,"accepting":false}
            """
        let info = DeviceInfo(
            deviceID: "ab", name: "PC", model: "M", os: "windows", trust: "unpaired",
            heif: true, accepting: false)
        #expect(CoreEvent(json: json) == .lookedUp(id: 4, info))
    }

    @Test func `a look_up_failed event decodes`() {
        let json = #"{"event":"look_up_failed","id":4,"reason":"identity","detail":"x"}"#
        #expect(CoreEvent(json: json) == .lookUpFailed(id: 4, reason: "identity"))
    }

    @Test(arguments: [
        "",
        "not json",
        #"{"event":"paired","id":1}"#,
        #"{"event":"looked_up"}"#,
        #"{"event":"looked_up","id":1}"#,
    ])
    func `anything else is no look-up result`(json: String) {
        #expect(CoreEvent(json: json) == .other)
    }

    @Test func `a long name fits the core without splitting a character`() {
        let name = AppPaths.clipped(String(repeating: "ş", count: 200))
        #expect(name.utf8.count == 254)
        #expect(name.allSatisfy { $0 == "ş" })
    }

    @Test func `an empty name falls back`() {
        #expect(AppPaths.clipped("") == "Mac")
    }

    @Test func `a data folder keeps everything inside it`() {
        let config = AppPaths.config(options: AppOptions(dataDir: "/tmp/osprey-a", probeSeconds: 1))
        #expect(config.dataDir == "/tmp/osprey-a")
        #expect(config.destination == "/tmp/osprey-a/received")
        #expect(config.name.hasPrefix("Probe "))
    }
}

@Suite struct PairedFirstTests {
    private func flood(_ count: Int) -> [BrowsedService] {
        (0..<count).map { index in
            service(String(format: "a%03d", index), id: String(format: "%016x", index))
        }
    }

    @Test func `a paired device gets its place in a full table`() {
        var table = PeerTable(ownID: idA)
        table.preferred = [idB]
        let services = flood(PeerTable.limit + 5) + [service("zzz", id: idB)]
        _ = table.update(services)
        #expect(table.peers.count == PeerTable.limit)
        #expect(table.peers[idB] != nil)
    }

    @Test func `a paired device pushes a stranger out of a table that is full`() {
        var table = PeerTable(ownID: idA)
        let services = flood(PeerTable.limit) + [service("zzz", id: idB)]
        _ = table.update(services)
        #expect(table.peers[idB] == nil)

        table.preferred = [idB]
        let changes = table.update(services)
        #expect(table.peers[idB] != nil)
        #expect(table.peers.count == PeerTable.limit)
        #expect(changes.filter { if case .removed = $0 { true } else { false } }.count == 1)
    }
}
