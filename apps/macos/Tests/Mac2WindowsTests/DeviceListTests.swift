import AppKit
import Testing

@testable import Mac2Windows

@Suite struct PeerTextTests {
    @Test(arguments: [
        ("\u{202E}gpj.exe", "gpj.exe"),
        ("a\u{2069}b\u{2066}c", "abc"),
        ("\u{2067}\u{061C}\u{200F}\u{200E}x\u{202C}\u{202A}\u{202B}\u{202D}", "x"),
        ("\u{206A}\u{206F}y", "y"),
    ])
    func `bidirectional controls go`(raw: String, plain: String) {
        #expect(PeerText(raw).plain == plain)
    }

    @Test func `a stray closer cannot end the isolate early`() {
        let text = PeerText("evil\u{2069}\u{202E}name").text
        #expect(text == "\u{2068}evilname\u{2069}")
    }

    @Test func `line breaks and controls become spaces`() {
        #expect(PeerText("a\nb\u{0}c\u{2028}d\u{2029}e\u{85}f").plain == "a b c d e f")
    }

    @Test func `joiners stay`() {
        let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}"
        #expect(PeerText(family).plain == family)
        #expect(PeerText("می\u{200C}خواهم").plain == "می\u{200C}خواهم")
    }

    @Test func `only controls leave nothing`() {
        #expect(PeerText("\u{202E}\u{2069} \n").plain.isEmpty)
    }
}

@Suite struct DeviceListTests {
    private func peer(_ id: String, _ visibility: ServiceRecord.Visibility) -> Peer {
        Peer(
            service: ServiceName(name: id, type: ServiceType.name, domain: "local."),
            record: ServiceRecord(id: id, visibility: visibility))
    }

    private func info(
        _ name: String, trust: String, os: String = "windows", model: String = "PC"
    ) -> DeviceInfo {
        DeviceInfo(
            deviceID: "abcdef0123456789", name: name, model: model, os: os, trust: trust,
            heif: false, accepting: true)
    }

    @Test func `a peer with no name yet has no row`() {
        #expect(Device.list(peers: ["a": peer("a", .everyone)], names: [:]).isEmpty)
    }

    @Test func `paired shows always and unpaired only while visible`() {
        let paired = Device(peer: peer("a", .paired), info: info("A", trust: "paired"))
        #expect(paired?.status == .paired)
        #expect(Device(peer: peer("b", .paired), info: info("B", trust: "unpaired")) == nil)
        let visible = Device(peer: peer("c", .everyone), info: info("C", trust: "unpaired"))
        #expect(visible?.status == .visible)
    }

    @Test func `paired comes first, then by name`() {
        let peers = [
            "1": peer("1", .everyone), "2": peer("2", .paired), "3": peer("3", .paired),
            "4": peer("4", .everyone),
        ]
        let names = [
            "1": info("Alpha", trust: "unpaired"), "2": info("zeta", trust: "paired"),
            "3": info("Beta", trust: "paired"), "4": info("Alpha", trust: "unpaired"),
        ]
        #expect(Device.list(peers: peers, names: names).map(\.id) == ["3", "2", "1", "4"])
    }

    @Test func `the kind follows the operating system`() {
        #expect(Device(peer: peer("a", .paired), info: info("A", trust: "paired"))?.kind == .desktop)
        #expect(
            Device(peer: peer("a", .paired), info: info("A", trust: "paired", os: "macos"))?.kind
                == .laptop)
    }

    @Test func `a name of controls falls back`() {
        let model = Device(
            peer: peer("a", .paired), info: info("\u{202E}", trust: "paired", model: "Mac15,3"))
        #expect(model?.name.plain == "Mac15,3")
        let id = Device(
            peer: peer("a", .paired), info: info("\u{202E}", trust: "paired", model: "\u{202E}"))
        #expect(id?.name.plain == "abcdef01")
    }
}
