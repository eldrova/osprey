import AppKit
import Foundation
import Security
import Testing

@testable import Mac2Windows

/// One timer a test fires by hand. A cancelled one must not run.
private final class ManualTimers {
    private(set) var delays: [TimeInterval] = []
    private var live: [(id: Int, work: () -> Void)] = []

    var schedule: Deadline.Schedule {
        { [self] delay, work in
            let id = delays.count
            delays.append(delay)
            live.append((id, work))
            return { [weak self] in self?.live.removeAll { $0.id == id } }
        }
    }

    var waiting: Int { live.count }

    func fire() {
        guard let first = live.first else { return }
        live.removeFirst()
        first.work()
    }
}

private final class StandInVisible: VisibleCore {
    private(set) var calls: [Bool] = []

    func setVisible(_ visible: Bool) {
        calls.append(visible)
    }
}

private final class StandInPair: PairCore {
    var code: String? = "481206"
    var pairID: UInt64? = 7
    private(set) var shown = 0
    private(set) var hidden = 0
    private(set) var paired: [(code: String, id: String)] = []
    private(set) var cancelled: [UInt64] = []

    func showCode() -> String? {
        shown += 1
        return code
    }

    func hideCode() {
        hidden += 1
    }

    func pair(code: String, with id: String) -> UInt64? {
        paired.append((code, id))
        return pairID
    }

    func cancel(_ id: UInt64) {
        cancelled.append(id)
    }
}

private let peerID = String(repeating: "ab", count: 32)
private let stranger = PairedDevice(deviceID: peerID, name: "PC", os: "windows", autoAccept: false)
private let row = Device(id: String(peerID.prefix(16)), name: "PC", kind: .desktop, status: .visible)

@Suite struct VisibleModeTests {
    private func mode() -> (VisibleMode, StandInVisible, ManualTimers) {
        let mode = VisibleMode()
        let core = StandInVisible()
        let timers = ManualTimers()
        mode.core = core
        mode.schedule = timers.schedule
        return (mode, core, timers)
    }

    @Test func `the switch turns itself off after ten minutes`() {
        let (mode, core, timers) = mode()
        var changes = 0
        mode.onChange = { changes += 1 }
        mode.toggle()
        #expect(mode.isOn)
        #expect(core.calls == [true])
        #expect(timers.delays == [600])

        timers.fire()
        #expect(!mode.isOn)
        #expect(core.calls == [true, false])
        #expect(changes == 2)
        #expect(timers.waiting == 0)
    }

    @Test func `off stops the timer`() {
        let (mode, core, timers) = mode()
        mode.set(true)
        mode.set(false)
        #expect(timers.waiting == 0)
        #expect(core.calls == [true, false])
    }

    @Test func `the first timer does not end a second period`() {
        let (mode, _, timers) = mode()
        mode.set(true)
        mode.set(false)
        mode.set(true)
        #expect(timers.delays == [600, 600])
        #expect(timers.waiting == 1)
        timers.fire()
        #expect(!mode.isOn)
    }

    @Test func `turning it on again starts the ten minutes over`() {
        let (mode, _, timers) = mode()
        mode.set(true)
        mode.set(true)
        #expect(timers.waiting == 1)
        #expect(timers.delays == [600, 600])
    }

    @Test func `a real timer runs on main and stops the mode`() async {
        let mode = VisibleMode()
        mode.schedule = { _, work in Deadline.after(0.02, work) }
        mode.set(true)
        for _ in 0..<100 where mode.isOn {
            try? await Task.sleep(for: .milliseconds(10))
        }
        #expect(!mode.isOn)
    }

    @Test func `a stopped real timer stays stopped`() async {
        var ran = false
        let stop = Deadline.after(0.02) { ran = true }
        stop()
        try? await Task.sleep(for: .milliseconds(80))
        #expect(!ran)
    }

    @Test func `a switch pressed before the core is up reaches it`() {
        let mode = VisibleMode()
        let timers = ManualTimers()
        mode.schedule = timers.schedule
        mode.set(true)
        let core = StandInVisible()
        mode.core = core
        #expect(core.calls == [true])
    }

    @Test func `pairing leaves on what a person turned on`() {
        let (mode, core, _) = mode()
        mode.set(true)
        mode.holdForPairing()
        mode.releaseFromPairing()
        #expect(mode.isOn)
        #expect(core.calls == [true])
    }

    @Test func `pairing turns off what it turned on`() {
        let (mode, core, timers) = mode()
        mode.holdForPairing()
        #expect(mode.isOn)
        mode.releaseFromPairing()
        #expect(!mode.isOn)
        #expect(core.calls == [true, false])
        #expect(timers.waiting == 0)
        mode.releaseFromPairing()
        #expect(core.calls == [true, false])
    }
}

@Suite struct PairFlowTests {
    /// `PairFlow.core` is weak, so the suite holds it.
    private let core = StandInPair()
    private let timers = ManualTimers()

    private func flow() -> PairFlow {
        let flow = PairFlow()
        flow.core = core
        flow.schedule = timers.schedule
        return flow
    }

    private func visible(_ flow: PairFlow) -> (VisibleMode, ManualTimers) {
        let mode = VisibleMode()
        let timers = ManualTimers()
        mode.schedule = timers.schedule
        flow.visible = mode
        return (mode, timers)
    }

    @Test func `add device shows a code and turns visible`() {
        let flow = self.flow()
        let (mode, _) = visible(flow)
        flow.begin()
        #expect(flow.phase == .code("481206"))
        #expect(core.shown == 1)
        #expect(mode.isOn)
        #expect(timers.delays == [120])
    }

    @Test func `no code is a failure a person can see`() {
        let flow = self.flow()
        let (mode, _) = visible(flow)
        core.code = nil
        flow.begin()
        #expect(flow.phase == .failed(reason: UIString.failedInternal.text))
        #expect(!mode.isOn)
    }

    @Test func `the code runs out by itself`() {
        let flow = self.flow()
        let (mode, _) = visible(flow)
        flow.begin()
        timers.fire()
        #expect(flow.phase == .failed(reason: UIString.pairFailedCodeExpired.text))
        #expect(core.hidden == 1)
        #expect(!mode.isOn)
        flow.begin()
        #expect(flow.phase == .code("481206"))
        #expect(mode.isOn)
    }

    @Test func `cancel withdraws the code`() {
        let flow = self.flow()
        let (mode, _) = visible(flow)
        flow.begin()
        flow.cancel()
        #expect(flow.phase == nil)
        #expect(core.hidden == 1)
        #expect(timers.waiting == 0)
        #expect(!mode.isOn)
    }

    @Test func `cancel with nothing running changes nothing`() {
        let flow = self.flow()
        var changes = 0
        flow.onChange = { changes += 1 }
        flow.cancel()
        #expect(changes == 0)
        #expect(core.hidden == 0)
    }

    @Test func `the other device pairing ends the code`() {
        let flow = self.flow()
        let (mode, _) = visible(flow)
        flow.begin()
        flow.handle(.paired(id: nil, stranger))
        #expect(flow.phase == .paired(peer: stranger.shownName))
        #expect(timers.waiting == 0)
        #expect(!mode.isOn)
        // The core spent it, so nothing is left to withdraw.
        #expect(core.hidden == 0)
    }

    @Test func `a stranger's failed try is no error here`() {
        let flow = self.flow()
        flow.begin()
        flow.handle(.pairFailed(id: nil, reason: "confirmation_failed"))
        flow.handle(.pairFailed(id: nil, reason: "connection"))
        #expect(flow.phase == .code("481206"))
    }

    @Test func `the third failed try ends the code the core has stopped taking`() {
        let flow = self.flow()
        flow.begin()
        for _ in 0..<3 {
            flow.handle(.pairFailed(id: nil, reason: "confirmation_failed"))
        }
        #expect(flow.phase == .failed(reason: UIString.pairFailedCodeInvalidated.text))
        #expect(core.hidden == 1)
    }

    @Test(arguments: ["code_expired", "code_invalidated"])
    func `a dead code ends at once`(reason: String) {
        let flow = self.flow()
        flow.begin()
        flow.handle(.pairFailed(id: nil, reason: reason))
        #expect(flow.phase == .failed(reason: UIString.pairFailedCodeInvalidated.text))
    }

    @Test func `a stranger's pairing with nothing on show is not ours`() {
        let flow = self.flow()
        flow.handle(.paired(id: nil, stranger))
        flow.handle(.pairFailed(id: nil, reason: "code_expired"))
        #expect(flow.phase == nil)
    }

    @Test func `choosing a device withdraws this side's code`() {
        let flow = self.flow()
        let (mode, _) = visible(flow)
        flow.begin()
        flow.choose(row)
        #expect(flow.phase == .entry(peer: row.name, notice: nil))
        #expect(core.hidden == 1)
        #expect(timers.waiting == 0)
        #expect(!mode.isOn)
    }

    @Test func `the sixth digit goes to the chosen device`() {
        let flow = self.flow()
        flow.begin()
        flow.choose(row)
        flow.submit("123456")
        #expect(core.paired.map(\.code) == ["123456"])
        #expect(core.paired.map(\.id) == [row.id])
        #expect(flow.phase == .pairing(peer: row.name, code: "123456"))
        flow.handle(.paired(id: 7, stranger))
        #expect(flow.phase == .paired(peer: stranger.shownName))
    }

    @Test func `a pairing of another id changes nothing`() {
        let flow = self.flow()
        flow.begin()
        flow.choose(row)
        flow.submit("123456")
        flow.handle(.paired(id: 8, stranger))
        flow.handle(.pairFailed(id: 8, reason: "refused"))
        flow.handle(.paired(id: nil, stranger))
        #expect(flow.phase == .pairing(peer: row.name, code: "123456"))
    }

    @Test func `a device out of reach says so and keeps the entry`() {
        let flow = self.flow()
        core.pairID = nil
        flow.begin()
        flow.choose(row)
        flow.submit("123456")
        #expect(flow.phase == .entry(peer: row.name, notice: UIString.failedConnection.text))
    }

    @Test func `a mistyped code reads as wrong and can be typed again`() {
        let flow = self.flow()
        flow.begin()
        flow.choose(row)
        flow.submit("000000")
        flow.handle(.pairFailed(id: 7, reason: "confirmation_failed"))
        #expect(flow.phase == .entry(peer: row.name, notice: UIString.pairFailedInvalidCode.text))
        flow.submit("481206")
        #expect(core.paired.count == 2)
    }

    @Test func `cancel stops a pairing on its way`() {
        let flow = self.flow()
        flow.begin()
        flow.choose(row)
        flow.submit("123456")
        flow.cancel()
        #expect(core.cancelled == [7])
        #expect(flow.phase == nil)
        flow.handle(.pairFailed(id: 7, reason: "cancelled"))
        #expect(flow.phase == nil)
    }

    @Test(arguments: [
        ("invalid_code", UIString.pairFailedInvalidCode),
        ("confirmation_failed", .pairFailedInvalidCode),
        ("code_expired", .pairFailedCodeExpired),
        ("refused", .pairFailedRefused),
        ("connection", .failedConnection),
        ("protocol", .failedProtocol),
        ("store", .failedStore),
        ("from a later version", .failedInternal),
    ])
    func `every reason has its text`(reason: String, text: UIString) {
        #expect(PairFlow.reasonText(reason) == text.text)
    }
}

@Suite struct PairModelTests {
    @Test func `only the code view lists nearby devices, and never a paired one`() {
        let paired = Device(id: "p", name: "Paired", kind: .laptop, status: .paired)
        let code = PairModel(phase: .code("481206"), nearby: [row, paired])
        #expect(code.nearby == [row])
        let entry = PairModel(phase: .entry(peer: row.name, notice: nil), nearby: [row])
        #expect(entry.nearby.isEmpty)
    }

    @Test func `a new device changes no code entry`() {
        let phase = PairFlow.Phase.entry(peer: row.name, notice: nil)
        #expect(PairModel(phase: phase, nearby: [row]) == PairModel(phase: phase, nearby: []))
    }

    @Test func `a name that reverses itself stays in its isolate`() {
        let peer = PeerText("\u{202E}gpj.exe")
        let model = PairModel(phase: .entry(peer: peer, notice: nil))
        #expect(!model.title.contains("\u{202E}"))
        #expect(model.title.contains("\u{2068}gpj.exe\u{2069}"))
    }

    @Test func `a long name leaves the verb in the title`() {
        let peer = PeerText("İSTANBUL-ŞİŞLİ-OFİS-BİLGİSAYARI-ÇOK-UZUN-BİR-İSİM")
        let title = PairModel(phase: .entry(peer: peer, notice: nil)).title
        #expect(title.contains("İSTANBUL-ŞİŞLİ-OFİS…"))
        #expect(!title.contains("BİLGİSAYARI"))
        let short = PairModel(phase: .entry(peer: row.name, notice: nil)).title
        #expect(short == UIString.pairTitle(peer: row.name.text))
    }

    @Test func `the code view has the sketch's height`() {
        #expect(PairView(model: PairModel(phase: .code("481206"))).frame.height == 188)
    }

    @Test func `a code reads out whole to a screen reader`() {
        let view = PairView(model: PairModel(phase: .code("481206")))
        let tiles = view.subviews.compactMap { $0 as? CodeTiles }.first
        #expect(tiles?.accessibilityLabel() == UIString.pairCodeLabel(code: "481206"))
    }

    @Test func `the entry takes the keyboard and the code view does not`() {
        let entry = PairView(model: PairModel(phase: .entry(peer: row.name, notice: nil)))
        #expect(entry.keyTarget is CodeEntry)
        #expect(PairView(model: PairModel(phase: .code("481206"))).keyTarget == nil)
    }
}

@Suite struct CodeEntryTests {
    private func entry() -> (CodeEntry, () -> [String]) {
        let entry = CodeEntry(frame: NSRect(origin: .zero, size: CodeTiles.size), label: "code")
        var codes: [String] = []
        entry.onComplete = { codes.append($0) }
        return (entry, { codes })
    }

    private func key(_ text: String, code: UInt16 = 0, flags: NSEvent.ModifierFlags = []) -> NSEvent {
        NSEvent.keyEvent(
            with: .keyDown, location: .zero, modifierFlags: flags, timestamp: 0, windowNumber: 0,
            context: nil, characters: text, charactersIgnoringModifiers: text, isARepeat: false,
            keyCode: code)!
    }

    @Test func `the sixth digit completes the code`() {
        let (entry, codes) = entry()
        for digit in "48120" {
            entry.keyDown(with: key(String(digit)))
        }
        #expect(entry.digits == "48120")
        #expect(codes().isEmpty)
        entry.keyDown(with: key("6"))
        #expect(codes() == ["481206"])
    }

    @Test func `backspace takes one digit back`() {
        let (entry, _) = entry()
        entry.keyDown(with: key("1"))
        entry.keyDown(with: key("2"))
        entry.keyDown(with: key("\u{7f}", code: 51))
        #expect(entry.digits == "1")
    }

    @Test func `only ASCII digits go in`() {
        let (entry, codes) = entry()
        for text in ["a", " ", "٣", "৩"] {
            entry.take(text.filter { $0.isASCII && $0.isNumber })
        }
        #expect(entry.digits.isEmpty)
        #expect(codes().isEmpty)
    }

    @Test func `a code with a space in it goes in whole`() {
        let (entry, codes) = entry()
        entry.take("481206123")
        #expect(codes() == ["481206"])
    }

    @Test func `a full code goes once and the boxes empty`() {
        let (entry, codes) = entry()
        entry.take("123456")
        #expect(entry.digits.isEmpty)
        entry.take("7")
        entry.take("8")
        #expect(codes() == ["123456"])
        #expect(entry.digits == "78")
    }

    @Test func `a screen reader hears what was typed`() {
        let (entry, _) = entry()
        entry.keyDown(with: key("4"))
        #expect(entry.accessibilityValue() as? String == "4")
    }
}

@Suite struct KeychainVaultTests {
    /// What the fake Keychain was asked.
    private nonisolated final class Calls: @unchecked Sendable {
        var added: [[CFString: Any]] = []
        var updated = 0
    }

    private func vault(
        copy: OSStatus = errSecSuccess,
        data: Data? = Data([1]),
        update: OSStatus = errSecSuccess,
        add: OSStatus = errSecSuccess,
        calls: Calls = Calls()
    ) -> KeychainVault {
        KeychainVault(
            service: "test",
            calls: KeychainCalls(
                copy: { _ in (copy, data) },
                update: { _, _ in
                    calls.updated += 1
                    return update
                },
                add: { attributes in
                    calls.added.append(attributes)
                    return add
                },
                delete: { _ in errSecSuccess }))
    }

    @Test func `a stored secret reads back`() throws {
        #expect(try vault().read("identity.key") == Data([1]))
    }

    @Test func `only a missing item reads as missing`() throws {
        #expect(try vault(copy: errSecItemNotFound, data: nil).read("identity.key") == nil)
    }

    /// A read that gave nil here would make a new device and lose every pairing.
    @Test(arguments: [
        errSecAuthFailed, errSecUserCanceled, errSecInteractionNotAllowed, errSecNotAvailable,
        errSecMissingEntitlement, errSecInternalComponent,
    ])
    func `any other status is a failure and never a missing item`(status: OSStatus) {
        #expect(throws: KeychainVault.Failure(status: status)) {
            try vault(copy: status, data: nil).read("identity.key")
        }
    }

    @Test func `success with no data is a failure`() {
        #expect(throws: KeychainVault.Failure.self) {
            try vault(data: nil).read("identity.key")
        }
    }

    @Test func `a write updates an item that is there`() throws {
        let calls = Calls()
        try vault(calls: calls).write("identity.key", Data([2]))
        #expect(calls.updated == 1)
        #expect(calls.added.isEmpty)
    }

    @Test func `a write adds only what is missing`() throws {
        let calls = Calls()
        try vault(update: errSecItemNotFound, calls: calls).write("identity.key", Data([2]))
        #expect(calls.added.count == 1)
        let added = try #require(calls.added.first)
        #expect(added[kSecAttrService] as? String == "test")
        #expect(added[kSecAttrAccount] as? String == "identity.key")
        #expect(added[kSecValueData] as? Data == Data([2]))
        // A data protection item needs an entitlement an ad-hoc signature cannot have.
        #expect(added[kSecUseDataProtectionKeychain] == nil)
    }

    @Test func `a refused update never adds a second item`() {
        let calls = Calls()
        #expect(throws: KeychainVault.Failure(status: errSecAuthFailed)) {
            try vault(update: errSecAuthFailed, calls: calls).write("identity.key", Data([2]))
        }
        #expect(calls.added.isEmpty)
    }

    @Test func `a refused add is a failure`() {
        #expect(throws: KeychainVault.Failure(status: errSecWrPerm)) {
            try vault(update: errSecItemNotFound, add: errSecWrPerm).write("a", Data([2]))
        }
    }

    @Test func `the app's items carry its bundle id`() {
        #expect(KeychainVault.service == "com.eldrova.mac2windows")
    }

    /// The one run against the real Keychain, on request, with a throwaway item and with user
    /// interaction off, so no dialog can come up: `M2W_KEYCHAIN_CHECK=1 swift test --filter
    /// KeychainVaultTests`. A locked keychain answers with a status and counts as nothing.
    @Test(.enabled(if: ProcessInfo.processInfo.environment["M2W_KEYCHAIN_CHECK"] == "1"))
    func `a secret round-trips through the real Keychain`() throws {
        var allowed: DarwinBoolean = true
        SecKeychainGetUserInteractionAllowed(&allowed)
        SecKeychainSetUserInteractionAllowed(false)
        defer { SecKeychainSetUserInteractionAllowed(allowed.boolValue) }

        let vault = KeychainVault(service: "com.eldrova.mac2windows.check.\(UUID().uuidString)")
        do {
            #expect(try vault.read("identity.key") == nil)
            try vault.write("identity.key", Data([1, 2, 3]))
            defer { try? vault.remove("identity.key") }
            #expect(try vault.read("identity.key") == Data([1, 2, 3]))
            try vault.write("identity.key", Data([4]))
            #expect(try vault.read("identity.key") == Data([4]))
            try vault.remove("identity.key")
            #expect(try vault.read("identity.key") == nil)
        } catch let failure as KeychainVault.Failure
            where failure.status == errSecInteractionNotAllowed
        {
            print("the keychain is locked, so nothing ran")
        }
    }
}

@Suite struct IdentityVaultTests {
    /// A Keychain in memory, by account, that counts what it was asked.
    private nonisolated final class Fake: @unchecked Sendable {
        var items: [String: Data] = [:]
        var refuse: [String: OSStatus] = [:]
        var reads: [String] = []
        var writes: [String] = []
        var deletes = 0

        var calls: KeychainCalls {
            KeychainCalls(
                copy: { query in
                    let account = query[kSecAttrAccount] as! String
                    self.reads.append(account)
                    if let status = self.refuse[account] { return (status, nil) }
                    guard let data = self.items[account] else { return (errSecItemNotFound, nil) }
                    return (errSecSuccess, data)
                },
                update: { query, changes in
                    let account = query[kSecAttrAccount] as! String
                    guard self.items[account] != nil else { return errSecItemNotFound }
                    self.writes.append(account)
                    self.items[account] = changes[kSecValueData] as? Data
                    return errSecSuccess
                },
                add: { attributes in
                    let account = attributes[kSecAttrAccount] as! String
                    self.writes.append(account)
                    self.items[account] = attributes[kSecValueData] as? Data
                    return errSecSuccess
                },
                delete: { _ in
                    self.deletes += 1
                    return errSecSuccess
                })
        }

        func vault() -> IdentityVault {
            IdentityVault(keychain: KeychainVault(service: "test", calls: calls))
        }
    }

    private func stored(_ fake: Fake) throws -> [String: Data] {
        try IdentityVault.decode(#require(fake.items[IdentityVault.account]))
    }

    private let key = Data([1, 1])
    private let cert = Data([2, 2, 2])

    @Test func `old items move into one and the next start reads only that one`() throws {
        let fake = Fake()
        fake.items = ["identity.key": key, "identity.cert": cert]
        let first = fake.vault()
        #expect(try first.read("identity.key") == key)
        #expect(try first.read("identity.cert") == cert)
        first.started()
        #expect(try stored(fake) == [
            "identity.key": key, "identity.cert": cert,
        ])
        // The old items stay, for a build before this one and for a move that went wrong.
        #expect(fake.items["identity.key"] == key)
        #expect(fake.items["identity.cert"] == cert)
        #expect(fake.deletes == 0)

        fake.reads = []
        let second = fake.vault()
        #expect(try second.read("identity.key") == key)
        #expect(try second.read("identity.cert") == cert)
        second.started()
        #expect(fake.reads == ["identity"])
        #expect(fake.writes == ["identity"])
    }

    @Test func `a new identity goes into one item only`() throws {
        let fake = Fake()
        let vault = fake.vault()
        #expect(try vault.read("identity.key") == nil)
        try vault.write("identity.cert", cert)
        try vault.write("identity.key", key)
        vault.started()
        #expect(fake.items.keys.sorted() == ["identity"])
        #expect(try stored(fake) == [
            "identity.key": key, "identity.cert": cert,
        ])
    }

    @Test func `a secret the one item lacks is read from its own item`() throws {
        let fake = Fake()
        fake.items = [
            "identity": try IdentityVault.encode(["identity.cert": cert]),
            "identity.key": key,
        ]
        let vault = fake.vault()
        #expect(try vault.read("identity.key") == key)
        #expect(try vault.read("identity.cert") == cert)
        vault.started()
        #expect(try stored(fake) == [
            "identity.key": key, "identity.cert": cert,
        ])
    }

    /// A refused read of the one item must not fall back to anything that could read as missing.
    @Test(arguments: [errSecAuthFailed, errSecUserCanceled, errSecInteractionNotAllowed])
    func `a refused read of the one item is a failure`(status: OSStatus) {
        let fake = Fake()
        fake.items = ["identity.key": key, "identity.cert": cert]
        fake.refuse = ["identity": status]
        #expect(throws: KeychainVault.Failure(status: status)) {
            try fake.vault().read("identity.key")
        }
    }

    @Test func `a refused read of an old item is a failure`() {
        let fake = Fake()
        fake.refuse = ["identity.key": errSecAuthFailed]
        #expect(throws: KeychainVault.Failure(status: errSecAuthFailed)) {
            try fake.vault().read("identity.key")
        }
    }

    @Test func `an item that does not decode is a failure, not a new device`() {
        let fake = Fake()
        fake.items = ["identity": Data("not a list".utf8), "identity.key": key]
        #expect(throws: KeychainVault.Failure(status: errSecDecode)) {
            try fake.vault().read("identity.key")
        }
    }

    @Test func `a move that does not read back is not trusted`() throws {
        let fake = Fake()
        fake.items = ["identity.key": key, "identity.cert": cert]
        let vault = fake.vault()
        _ = try vault.read("identity.key")
        _ = try vault.read("identity.cert")
        fake.refuse = ["identity": errSecInteractionNotAllowed]
        vault.started()
        // The old items still hold the identity for the next start.
        #expect(fake.items["identity.key"] == key)
        #expect(fake.items["identity.cert"] == cert)
        #expect(fake.deletes == 0)
    }

    @Test func `a start that read nothing old writes nothing`() throws {
        let fake = Fake()
        fake.items = ["identity": try IdentityVault.encode(["identity.key": key, "identity.cert": cert])]
        let vault = fake.vault()
        _ = try vault.read("identity.key")
        _ = try vault.read("identity.cert")
        vault.started()
        #expect(fake.writes.isEmpty)
    }

    /// `M2W_KEYCHAIN_CHECK=1 swift test --filter IdentityVaultTests`, with a throwaway service and
    /// user interaction off, as for `KeychainVaultTests`.
    @Test(.enabled(if: ProcessInfo.processInfo.environment["M2W_KEYCHAIN_CHECK"] == "1"))
    func `the move round-trips through the real Keychain`() throws {
        var allowed: DarwinBoolean = true
        SecKeychainGetUserInteractionAllowed(&allowed)
        SecKeychainSetUserInteractionAllowed(false)
        defer { SecKeychainSetUserInteractionAllowed(allowed.boolValue) }

        let keychain = KeychainVault(service: "com.eldrova.mac2windows.check.\(UUID().uuidString)")
        defer {
            try? keychain.remove("identity.key")
            try? keychain.remove("identity.cert")
            try? keychain.remove(IdentityVault.account)
        }
        do {
            try keychain.write("identity.key", key)
            try keychain.write("identity.cert", cert)
            let first = IdentityVault(keychain: keychain)
            #expect(try first.read("identity.key") == key)
            #expect(try first.read("identity.cert") == cert)
            first.started()
            try keychain.remove("identity.key")
            try keychain.remove("identity.cert")
            let second = IdentityVault(keychain: keychain)
            #expect(try second.read("identity.key") == key)
            #expect(try second.read("identity.cert") == cert)
        } catch let failure as KeychainVault.Failure
            where failure.status == errSecInteractionNotAllowed
        {
            print("the keychain is locked, so nothing ran")
        }
    }
}

@Suite struct MemoryVaultTests {
    @Test func `each vault is its own device`() throws {
        let first = MemoryVault()
        try first.write("identity.key", Data([1]))
        #expect(try first.read("identity.key") == Data([1]))
        #expect(try MemoryVault().read("identity.key") == nil)
    }
}

@Suite struct PairingEventTests {
    @Test func `the side that typed gets its id`() {
        let event = CoreEvent(
            json: #"{"event":"paired","id":3,"device_id":"ab","name":"PC","os":"windows","auto_accept":true}"#)
        #expect(
            event
                == .paired(
                    id: 3,
                    PairedDevice(deviceID: "ab", name: "PC", os: "windows", autoAccept: true)))
    }

    @Test func `the side that showed the code has no id`() {
        let event = CoreEvent(
            json: #"{"event":"paired","device_id":"ab","name":"PC","os":"macos","auto_accept":false}"#)
        #expect(
            event
                == .paired(
                    id: nil,
                    PairedDevice(deviceID: "ab", name: "PC", os: "macos", autoAccept: false)))
    }

    @Test func `a failure reads with and without an id`() {
        #expect(
            CoreEvent(json: #"{"event":"pair_failed","id":3,"reason":"refused","detail":""}"#)
                == .pairFailed(id: 3, reason: "refused"))
        #expect(
            CoreEvent(json: #"{"event":"pair_failed","reason":"refused","detail":""}"#)
                == .pairFailed(id: nil, reason: "refused"))
    }

    @Test func `the peer list reads as the core writes it`() throws {
        let json = #"[{"device_id":"ab","name":"PC","os":"windows","auto_accept":true}]"#
        let list = try JSONDecoder().decode([PairedDevice].self, from: Data(json.utf8))
        #expect(list == [PairedDevice(deviceID: "ab", name: "PC", os: "windows", autoAccept: true)])
    }

    @Test func `the peer list carries allow_control`() throws {
        let json = #"[{"device_id":"ab","name":"PC","os":"windows","auto_accept":false,"allow_control":true}]"#
        let list = try JSONDecoder().decode([PairedDevice].self, from: Data(json.utf8))
        #expect(list.first?.allowControl == true)
    }

    @Test func `control events read as the core writes them`() {
        #expect(
            CoreEvent(json: #"{"event":"control_started","id":4,"device_id":"ab"}"#)
                == .controlStarted(id: 4, deviceID: "ab"))
        let ended = CoreEvent(
            json: #"{"event":"control_ended","id":4,"direction":"controlled","state":"cancelled","reason":"user","device_id":"ab"}"#)
        #expect(
            ended
                == .controlEnded(
                    ControlEnd(id: 4, direction: "controlled", state: "cancelled", reason: "user", deviceID: "ab")))
        #expect(CoreEvent(json: #"{"event":"control_started","id":4}"#) == .other)
    }

    @Test func `a pair request names the device a look-up proved`() throws {
        let data = try JSONEncoder().encode(
            PairRequest(host: "h", port: 1, code: "000000", deviceID: "ab"))
        let json = try #require(JSONSerialization.jsonObject(with: data) as? [String: Any])
        #expect(Set(json.keys) == ["host", "port", "code", "device_id"])
    }

    @Test func `a name that draws nothing falls back to the id`() {
        let device = PairedDevice(deviceID: peerID, name: "\u{200B} ", os: "macos", autoAccept: false)
        #expect(device.shownName.plain == String(peerID.prefix(8)))
        #expect(device.kind == .laptop)
        #expect(device.advertisedID.count == ServiceRecord.idLength)
    }
}

@Suite struct SettingsViewTests {
    @Test func `each paired device has a switch and a remove control`() {
        let view = SettingsView(model: .sample)
        let rows = view.subviews.flatMap(\.subviews).compactMap { $0 as? PairedRow }
        #expect(rows.count == 3)
        #expect(rows.allSatisfy { $0.subviews.contains { $0 is PanelSwitch } })
        #expect(rows.allSatisfy { $0.subviews.contains { $0 is IconButton } })
    }

    @Test func `the switch and Remove reach the core with that device's id`() {
        var switched: [(String, Bool)] = []
        var forgotten: [String] = []
        var actions = PanelActions.inert
        actions.setAutoAccept = { switched.append(($0, $1)) }
        actions.forget = { forgotten.append($0) }
        let device = SettingsModel.sample.devices[0]
        let row = PairedRow(device: device, renaming: false, actions: actions)
        (row.subviews.first { $0 is PanelSwitch } as? PanelSwitch)?.onPress?()
        #expect(switched.map(\.0) == [device.deviceID])
        #expect(switched.map(\.1) == [false])
        // Rename comes first, then Remove.
        (row.subviews.last { $0 is IconButton } as? IconButton)?.onPress?()
        #expect(forgotten == [device.deviceID])
    }

    @Test func `Rename and Save reach the coordinator through the row`() {
        var started: [String] = []
        var saved: [String] = []
        var actions = PanelActions.inert
        actions.startRename = { started.append($0) }
        actions.saveName = { saved.append($0) }
        actions.renameDraft = { "Office" }
        let device = SettingsModel.sample.devices[0]
        let plain = PairedRow(device: device, renaming: false, actions: actions)
        #expect(plain.field == nil)
        (plain.subviews.first { $0 is IconButton } as? IconButton)?.onPress?()
        #expect(started == [device.deviceID])
        let row = PairedRow(device: device, renaming: true, actions: actions)
        #expect(row.field?.stringValue == "Office")
        #expect(row.field?.placeholderString == device.ownName.plain)
        (row.subviews.first { $0 is IconButton } as? IconButton)?.onPress?()
        #expect(saved == ["Office"])
    }

    @Test func `a name given here wins, and one that draws nothing falls back`() throws {
        let id = String(repeating: "a", count: 64)
        let json =
            #"{"device_id":"\#(id)","name":"PC","os":"windows","auto_accept":false,"custom_name":"Office"}"#
        let device = try JSONDecoder().decode(PairedDevice.self, from: Data(json.utf8))
        #expect(device.shownName.plain == "Office")
        #expect(device.ownName.plain == "PC")
        var blank = device
        blank.customName = "\u{200B}"
        #expect(blank.shownName.plain == "PC")
        blank.customName = nil
        #expect(blank.shownName.plain == "PC")
    }

    @Test func `a peer's name stays clean in what a screen reader hears`() {
        let device = SettingsModel.sample.devices[2]
        let row = PairedRow(device: device, renaming: false, actions: nil)
        let labels = row.subviews.compactMap { $0.accessibilityLabel() } + [row.accessibilityLabel() ?? ""]
        #expect(labels.count == 4)
        #expect(labels.allSatisfy { !$0.contains("\u{202E}") })
    }

    @Test func `a long list scrolls`() {
        var model = SettingsModel.sample
        model.devices = (0..<8).map {
            PairedDevice(
                deviceID: String(repeating: "\($0)", count: 64), name: "PC", os: "macos",
                autoAccept: false)
        }
        let view = SettingsView(model: model)
        #expect(view.subviews.contains { $0 is NSScrollView })
        var five = model
        five.devices = Array(model.devices.prefix(5))
        #expect(SettingsView(model: five).frame.height == view.frame.height)
    }

    @Test func `Remove all shows only with paired devices and reaches its action`() {
        var pressed = 0
        var actions = PanelActions.inert
        actions.forgetAll = { pressed += 1 }
        let title = UIString.settingsRemoveAll.text
        let view = SettingsView(model: .sample, actions: actions)
        let button = view.subviews.compactMap { $0 as? ActionButton }
            .first { $0.accessibilityLabel() == title }
        #expect(button != nil)
        button?.onPress?()
        #expect(pressed == 1)
        var empty = SettingsModel.sample
        empty.devices = []
        let none = SettingsView(model: empty).subviews.compactMap { $0 as? ActionButton }
        #expect(!none.contains { $0.accessibilityLabel() == title })
    }

    @Test func `a theme press turns what shows and returns to the system`() {
        #expect(PanelTheme.flipped(system: .dark, choice: nil) == .light)
        #expect(PanelTheme.flipped(system: .dark, choice: .light) == nil)
        #expect(PanelTheme.flipped(system: .light, choice: nil) == .dark)
        #expect(PanelTheme.flipped(system: .light, choice: .dark) == nil)
        let suite = "com.eldrova.mac2windows.tests.theme"
        let defaults = UserDefaults(suiteName: suite)!
        defer { defaults.removePersistentDomain(forName: suite) }
        let settings = AppSettings(defaults: defaults)
        #expect(settings.theme == nil)
        settings.theme = .dark
        #expect(settings.theme == .dark)
        settings.theme = nil
        #expect(settings.theme == nil)
    }

    @Test func `the theme button names the theme a press turns to`() {
        for (appearance, label) in [
            (NSAppearance.Name.aqua, UIString.idleThemeToDark),
            (.darkAqua, .idleThemeToLight),
        ] {
            let view = IdleView(model: IdleModel(devices: [], visibleToEveryone: false))
            view.appearance = NSAppearance(named: appearance)
            let button = view.subviews.compactMap { $0 as? IconButton }
                .first { $0.accessibilityLabel() == label.text }
            #expect(button != nil, "\(appearance.rawValue)")
        }
    }

    @Test func `a refused change takes a line`() {
        var model = SettingsModel.sample
        let plain = SettingsView(model: model).frame.height
        model.notice = UIString.failedStore.text
        #expect(SettingsView(model: model).frame.height > plain)
    }
}
