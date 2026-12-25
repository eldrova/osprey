import AppKit
import ImageIO
import Testing
import UniformTypeIdentifiers
import UserNotifications

@testable import Osprey

private func asked(
    id: UInt64 = 1,
    sender: String = "Peer",
    trust: String = "paired",
    size: UInt64 = 5,
    items: [IncomingAsk.Item],
    preview: String? = nil
) -> IncomingAsk {
    IncomingAsk(
        id: id,
        deviceID: "abcdef0123456789",
        senderName: sender,
        trust: trust,
        items: items,
        totalSize: size,
        previewJPEG: preview)
}

private func file(_ path: String) -> IncomingAsk.Item {
    IncomingAsk.Item(kind: "file", path: path)
}

private func folder(_ path: String) -> IncomingAsk.Item {
    IncomingAsk.Item(kind: "dir", path: path)
}

private func text(preview: String) -> IncomingAsk.Item {
    IncomingAsk.Item(kind: "text", preview: preview)
}

private func link(_ url: String) -> IncomingAsk.Item {
    IncomingAsk.Item(kind: "url", content: url)
}

/// Base64 of an image with these pixels, in any type.
private func encoded(side: Int, type: UTType = .jpeg) throws -> String {
    let context = try #require(
        CGContext(
            data: nil,
            width: side,
            height: side,
            bitsPerComponent: 8,
            bytesPerRow: 0,
            space: CGColorSpace(name: CGColorSpace.sRGB)!,
            bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue))
    context.setFillColor(CGColor(srgbRed: 0.2, green: 0.5, blue: 0.7, alpha: 1))
    context.fill(CGRect(x: 0, y: 0, width: side, height: side))
    let output = NSMutableData()
    let destination = try #require(
        CGImageDestinationCreateWithData(output, type.identifier as CFString, 1, nil))
    CGImageDestinationAddImage(destination, try #require(context.makeImage()), nil)
    #expect(CGImageDestinationFinalize(destination))
    return (output as Data).base64EncodedString()
}

private final class FakeReceiveCore: ReceiveCore {
    var answers: [(id: UInt64, accept: Bool)] = []
    var cancelled: [UInt64] = []

    func respond(toAsk id: UInt64, accept: Bool) {
        answers.append((id, accept))
    }

    func cancel(_ id: UInt64) {
        cancelled.append(id)
    }
}

/// A clock a test moves by hand.
private final class Clock {
    var time: TimeInterval = 100
}

@Suite struct AppSettingsTests {
    /// A suite of its own, so no test reads or writes the app's real defaults.
    private func withSettings(_ body: (AppSettings) throws -> Void) throws {
        let name = "osprey-tests-\(UUID().uuidString)"
        let defaults = try #require(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        try body(AppSettings(defaults: defaults))
    }

    @Test func `the default is Downloads`() throws {
        try withSettings { settings in
            let downloads = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask)[0]
            #expect(settings.usableReceiveFolder == nil)
            #expect(AppPaths.config(options: AppOptions(), settings: settings).destination == downloads.path)
        }
    }

    @Test func `a chosen folder takes over`() throws {
        try withSettings { settings in
            let chosen = FileManager.default.temporaryDirectory.path
            settings.receiveFolder = chosen
            #expect(AppPaths.config(options: AppOptions(), settings: settings).destination == chosen)
            #expect(AppPaths.receiveFolder(options: AppOptions(), settings: settings).path == chosen)
        }
    }

    @Test func `a folder that is gone falls back to Downloads`() throws {
        try withSettings { settings in
            let downloads = FileManager.default.urls(for: .downloadsDirectory, in: .userDomainMask)[0]
            settings.receiveFolder = "/no/such/folder/osprey"
            #expect(AppPaths.config(options: AppOptions(), settings: settings).destination == downloads.path)
        }
    }

    @Test func `a file is no folder`() throws {
        try withSettings { settings in
            settings.receiveFolder = "/etc/hosts"
            #expect(settings.usableReceiveFolder == nil)
        }
    }

    @Test func `a probe keeps to its own folder`() throws {
        try withSettings { settings in
            settings.receiveFolder = FileManager.default.temporaryDirectory.path
            let options = AppOptions(dataDir: "/tmp/osprey-a", probeSeconds: 1)
            #expect(AppPaths.config(options: options, settings: settings).destination == "/tmp/osprey-a/received")
        }
    }
}

@Suite struct AskEventTests {
    @Test func `an ending carries its text and links`() {
        let event = CoreEvent(
            json: """
                {"event":"ended","id":3,"direction":"receive","state":"done","files":["/a"],\
                "texts":["t\\u0000x"],"urls":["https://a.example/"]}
                """)
        #expect(
            event
                == .ended(
                    TransferEnd(
                        id: 3, direction: "receive", state: "done", files: ["/a"],
                        texts: ["t\0x"], urls: ["https://a.example/"])))
    }

    private let json = #"""
        {"event":"ask","id":7,"transfer_id":"t","device_id":"d","sender_name":"PC","trust":"unpaired",
        "items":[{"id":"1","kind":"file","path":"a/b.jpg","size":9,"mtime":12},
        {"id":"2","kind":"url","content":"https://a.example/"}],
        "total_size":9,"preview_jpeg":"/9j/"}
        """#

    @Test func `the core's ask decodes in full`() throws {
        guard case .ask(let ask) = CoreEvent(json: json) else {
            Issue.record("not an ask")
            return
        }
        #expect(ask.id == 7)
        #expect(ask.deviceID == "d")
        #expect(ask.senderName == "PC")
        #expect(ask.trust == "unpaired")
        #expect(ask.totalSize == 9)
        #expect(ask.previewJPEG == "/9j/")
        #expect(ask.items == [file("a/b.jpg"), link("https://a.example/")])
    }

    @Test func `auto_accepted is the same with no question`() {
        let auto = json.replacingOccurrences(of: #""event":"ask""#, with: #""event":"auto_accepted""#)
        guard case .autoAccepted(let ask) = CoreEvent(json: auto) else {
            Issue.record("not auto_accepted")
            return
        }
        #expect(ask.id == 7)
    }

    @Test func `a broken ask is no event`() {
        #expect(CoreEvent(json: #"{"event":"ask","id":7,"items":[]}"#) == .other)
    }

    @Test func `an ended event gives its final paths`() {
        let json = #"{"event":"ended","id":1,"direction":"receive","state":"done","files":["/a/b"]}"#
        #expect(
            CoreEvent(json: json)
                == .ended(TransferEnd(id: 1, direction: "receive", state: "done", files: ["/a/b"])))
    }

    @Test func `a size past Int64 does not trap`() {
        let model = IncomingModel(asked(size: .max, items: [file("a")]))
        #expect(model.sizeLine() != nil)
    }
}

@Suite struct IncomingModelTests {
    @Test func `a folder's files count as one folder`() {
        let items = [folder("Trip")] + (0..<500).map { file("Trip/\($0).jpg") }
        let model = IncomingModel(asked(items: items))
        #expect(model.summary == ItemKind.summary([.folder]))
        #expect(model.tiles == 1)
        #expect(model.icon == .folder)
    }

    @Test func `a folder with no entry of its own still counts once`() {
        let model = IncomingModel(asked(items: [file("Trip/a.jpg"), file("Trip/b.jpg")]))
        #expect(model.summary == ItemKind.summary([.folder]))
    }

    @Test func `kinds come from the name`() {
        #expect(
            IncomingModel(asked(items: [file("a.JPG"), file("b.heic"), file("c.png")])).summary
                == ItemKind.summary([.photo, .photo, .photo]))
        #expect(IncomingModel(asked(items: [file("a.mov")])).summary == ItemKind.summary([.video]))
        #expect(IncomingModel(asked(items: [file("a.pdf")])).summary == ItemKind.summary([.file]))
        #expect(
            IncomingModel(asked(items: [file("a.pdf"), file("b.png")])).summary
                == ItemKind.summary([.file, .photo]))
    }

    @Test func `the stack stops at three`() {
        let model = IncomingModel(asked(items: (0..<9).map { file("\($0).png") }))
        #expect(model.tiles == 3)
    }

    @Test func `a short text has no line and shows kind and size`() {
        let model = IncomingModel(asked(size: 42, items: [text(preview: "")]))
        #expect(model.line == nil)
        #expect(model.summary == ItemKind.summary([.text]))
        #expect(model.icon == .text)
        #expect(model.sizeLine() != nil)
        #expect(model.warning == UIString.incomingTextUnseen.text)
    }

    @Test func `a long text shows its start`() {
        let start = String(repeating: "The start. ", count: 24)
        let model = IncomingModel(asked(items: [text(preview: start)]))
        #expect(model.line == PeerText("\(start)…"))
        #expect(model.warning == nil)
    }

    @Test func `the warning is about text, whatever comes with it`() {
        let long = String(repeating: "The start. ", count: 24)
        #expect(IncomingModel(asked(items: [file("a.pdf")])).warning == nil)
        #expect(IncomingModel(asked(items: [link("https://a.b/")])).warning == nil)
        #expect(IncomingModel(asked(items: [file("a"), text(preview: "")])).warning != nil)
        #expect(
            IncomingModel(asked(items: [text(preview: long), text(preview: long)])).warning == nil)
    }

    @Test func `a link shows in full and has no size`() {
        let model = IncomingModel(asked(size: 0, items: [link("https://a.example/b")]))
        #expect(model.line == PeerText("https://a.example/b", direction: .leftToRight))
        #expect(model.sizeLine() == nil)
    }

    @Test func `one file gives its name, and several none`() {
        #expect(IncomingModel(asked(items: [file("a.pdf")])).line == PeerText("a.pdf", direction: .leftToRight))
        #expect(IncomingModel(asked(items: [file("a.pdf"), file("b.pdf")])).line == nil)
    }

    @Test func `peer text cannot reorder what a person reads`() {
        let model = IncomingModel(
            asked(sender: "PC\u{202E}gpj", items: [file("exe\u{202E}.jpg")]))
        #expect(model.sender.plain == "PCgpj")
        #expect(model.line?.plain == "exe.jpg")
    }

    @Test func `a name with nothing left falls back to the id`() {
        let model = IncomingModel(asked(sender: "\u{202E}\u{200F}", items: [file("a")]))
        #expect(model.sender.plain == "abcdef01")
    }

    @Test func `an unpaired peer says so`() {
        let model = IncomingModel(asked(trust: "unpaired", size: 2_000_000, items: [file("a")]))
        #expect(!model.paired)
        #expect(model.sizeLine() != LocaleFormat.size(2_000_000))
        #expect(model.sizeLine()?.contains(LocaleFormat.size(2_000_000)) == true)
        let bare = IncomingModel(asked(trust: "unpaired", size: 0, items: [link("https://a.b/")]))
        #expect(bare.sizeLine() == UIString.incomingNotPaired.text)
    }

    @Test func `a whole Ask frame does not hold the main thread`() {
        // About 1 MiB of JSON, the frame limit, with the worst kind of items.
        let items = (0..<16_000).map { file("name-\($0).ext\($0)") }
        let clock = ContinuousClock()
        let elapsed = clock.measure { _ = IncomingModel(asked(items: items)) }
        #expect(elapsed < .milliseconds(1_000), "\(elapsed)")
    }
}

@Suite struct PreviewDecodeTests {
    @Test func `a thumbnail decodes`() throws {
        let image = try #require(MediaPreview.image(fromBase64: encoded(side: 320)))
        #expect(max(image.width, image.height) <= 192)
    }

    @Test func `an ask carries it to the model`() throws {
        let model = IncomingModel(asked(items: [file("a.jpg")], preview: try encoded(side: 64)))
        #expect(model.preview != nil)
    }

    @Test func `a claimed size past the limit is refused unread`() throws {
        #expect(MediaPreview.image(fromBase64: try encoded(side: 2_000)) == nil)
    }

    @Test func `anything but a JPEG is refused`() throws {
        #expect(MediaPreview.image(fromBase64: try encoded(side: 32, type: .png)) == nil)
        #expect(MediaPreview.image(fromBase64: "not base64!") == nil)
        #expect(MediaPreview.image(fromBase64: "/9j/") == nil)
        #expect(MediaPreview.image(fromBase64: "") == nil)
    }

    @Test func `more than the protocol allows is refused`() {
        let large = Data(repeating: 0xff, count: MediaPreview.largest + 1)
        #expect(MediaPreview.image(fromBase64: large.base64EncodedString()) == nil)
    }
}

@Suite struct IncomingLineTests {
    private let start = String(repeating: "Dear team, ", count: 23)

    private func model(_ items: [IncomingAsk.Item]) -> IncomingModel {
        IncomingModel(asked(items: items))
    }

    @Test(arguments: [
        String(repeating: " ", count: 256),
        String(repeating: "\n", count: 256),
        String(repeating: "\u{200B}", count: 80),
        String(repeating: "\u{2800}", count: 80),
        ".",
        "Hi",
    ])
    func `a preview that says nothing counts as none`(preview: String) {
        let incoming = model([text(preview: preview)])
        #expect(incoming.unseenText)
        #expect(incoming.line == nil)
        #expect(incoming.warning == UIString.incomingTextUnseen.text)
    }

    @Test func `a real preview needs no warning and shows that it goes on`() {
        let incoming = model([text(preview: start)])
        #expect(!incoming.unseenText)
        #expect(incoming.line?.plain.hasSuffix("…") == true)
    }

    @Test func `one previewed text does not hide an unseen one beside it`() {
        let incoming = model([text(preview: start), text(preview: "")])
        #expect(incoming.unseenText)
        #expect(incoming.warning == UIString.incomingSomeTextUnseen.text)
    }

    @Test func `a warning under a link says which thing it means`() {
        let incoming = model([text(preview: ""), link("https://example.com/")])
        #expect(incoming.warning == UIString.incomingSomeTextUnseen.text)
    }

    @Test(arguments: [
        "invoice.pdf" + String(repeating: "\u{3000}", count: 120) + ".exe",
        "invoice.pdf" + String(repeating: "\u{2800}", count: 200) + ".exe",
        String(repeating: "Quarterly report for the finance team ", count: 6) + ".pdf.exe",
    ])
    func `a long name keeps its real extension in view`(name: String) throws {
        let line = try #require(model([file(name)]).line)
        #expect(line.plain.hasSuffix(".exe"))
        #expect(line.plain.count <= 48)
    }

    @Test func `a long link keeps the end of its host`() throws {
        let long = "https://paypal.com." + String(repeating: "a", count: 1900) + ".evil.example/pay?x=1"
        let line = try #require(model([link(long)]).line)
        #expect(line.plain.contains(".evil.example/"))
        #expect(line.plain.hasPrefix("https://…"))
        #expect(line.plain.count <= 60)
    }

    @Test func `a long path leaves the host alone`() {
        let long = "https://example.com/" + String(repeating: "a", count: 300)
        let shown = IncomingModel.shownLink(long)
        #expect(shown.hasPrefix("https://example.com/aaa"))
        #expect(shown.hasSuffix("…"))
        #expect(shown.count <= 48)
    }

    @Test func `a short link stays whole`() {
        #expect(IncomingModel.shownLink("https://example.com/a") == "https://example.com/a")
    }

    @Test(arguments: ["\u{05C0}Fatura-Ekim.pdf\u{05C0}.app", "שלום.exe report 123"])
    func `a file name reads left to right whatever its first character`(name: String) throws {
        let line = try #require(model([file(name)]).line)
        #expect(line.text.unicodeScalars.first == "\u{2066}")
    }
}

@Suite struct PeerTextInkTests {
    @Test(arguments: [
        "\u{3164}", "\u{2800}", "\u{00AD}", "\u{FEFF}", "\u{2060}", "\u{200C}\u{200D}", "\u{034F}",
        "\u{FE0F}", "\u{E0041}", "\u{FFFC}", "  ",
    ])
    func `a name that draws nothing is empty`(raw: String) {
        #expect(PeerText(raw).plain.isEmpty)
    }

    @Test(arguments: ["a", "1", "!", "😀", "€", "ش", "你"])
    func `anything that draws stays`(raw: String) {
        #expect(PeerText(raw).plain == raw)
    }

    @Test func `a blank sender falls back to the id`() {
        let incoming = IncomingModel(asked(sender: "\u{3164}\u{2800}", items: [file("a")]))
        #expect(incoming.sender.plain == "abcdef01")
    }
}

@Suite struct ReceiveFlowTests {
    private func flow(_ core: FakeReceiveCore) -> ReceiveFlow {
        let flow = ReceiveFlow()
        flow.core = core
        flow.folder = ReceiveFolder(path: "/x/Inbox")
        return flow
    }

    private func end(
        _ id: UInt64, _ state: String, reason: String? = nil, files: [String]? = nil,
        texts: [String]? = nil, urls: [String]? = nil, direction: String = "receive"
    ) -> CoreEvent {
        .ended(
            TransferEnd(
                id: id, direction: direction, state: state, reason: reason, files: files,
                texts: texts, urls: urls))
    }

    private func phase(_ flow: ReceiveFlow) -> SendPhase? {
        if case .send(let model) = flow.shown {
            return model.phase
        }
        return nil
    }

    @Test func `an Ask shows and asks for attention`() {
        let flow = flow(FakeReceiveCore())
        var changes: [ReceiveFlow.Change] = []
        flow.onChange = { changes.append($0) }
        flow.handle(.ask(asked(items: [file("a")])))
        guard case .incoming(let model) = flow.shown else {
            Issue.record("no ask on show")
            return
        }
        #expect(model.id == 1)
        #expect(changes == [.attention])
    }

    @Test func `Accept answers the core and moves on`() {
        let core = FakeReceiveCore()
        let flow = flow(core)
        flow.handle(.ask(asked(items: [file("a")])))
        flow.answer(1, accept: true)
        #expect(core.answers.first?.accept == true)
        #expect(flow.asks.isEmpty)
        #expect(phase(flow) == .receiving(summary: ItemKind.summary([.file])))
        #expect(flow.ring == 0)
    }

    private func progress(
        _ id: UInt64, _ done: UInt64, of total: UInt64 = 100, name: String? = nil,
        secondsLeft: UInt64? = nil
    ) -> CoreEvent {
        .progress(
            TransferProgress(
                id: id, bytesDone: done, bytesTotal: total, currentName: name,
                secondsLeft: secondsLeft))
    }

    @Test func `progress fills the meter and the ring`() {
        let flow = flow(FakeReceiveCore())
        var changes: [ReceiveFlow.Change] = []
        flow.handle(.ask(asked(items: [file("a.jpg"), file("b.jpg")])))
        flow.answer(1, accept: true)
        flow.onChange = { changes.append($0) }
        flow.handle(progress(1, 25, name: "a.jpg", secondsLeft: 8))
        let meter = SendMeter(
            bytesDone: 25, bytesTotal: 100, file: PeerText("a.jpg"), secondsLeft: 8)
        #expect(phase(flow) == .receiving(summary: ItemKind.summary([.photo, .photo]), meter: meter))
        #expect(flow.ring == 0.25)
        #expect(changes == [.quiet])
        flow.handle(progress(1, 25, name: "a.jpg", secondsLeft: 8))
        #expect(changes == [.quiet], "the same numbers again change nothing")
        flow.handle(progress(1, 100, name: "b.jpg"))
        #expect(flow.ring == 1)
        #expect(phase(flow)?.meter?.file == PeerText("b.jpg"))
    }

    @Test func `progress reaches an auto-accepted transfer`() {
        let flow = flow(FakeReceiveCore())
        flow.handle(.autoAccepted(asked(id: 4, items: [file("a")])))
        #expect(flow.ring == 0)
        flow.handle(progress(4, 50))
        #expect(flow.ring == 0.5)
        #expect(phase(flow)?.meter?.bytesDone == 50)
    }

    @Test func `progress for an id no Ask gave is ignored`() {
        let flow = flow(FakeReceiveCore())
        var changes: [ReceiveFlow.Change] = []
        flow.onChange = { changes.append($0) }
        flow.handle(progress(7, 50))
        #expect(flow.shown == nil)
        #expect(flow.ring == nil)
        #expect(changes.isEmpty)
    }

    @Test func `progress before the accept is ignored`() {
        let flow = flow(FakeReceiveCore())
        flow.handle(.ask(asked(items: [file("a")])))
        var changes: [ReceiveFlow.Change] = []
        flow.onChange = { changes.append($0) }
        flow.handle(progress(1, 50))
        #expect(changes.isEmpty)
        #expect(flow.ring == nil)
        flow.answer(1, accept: true)
        #expect(phase(flow) == .receiving(summary: ItemKind.summary([.file])))
        #expect(flow.ring == 0)
    }

    @Test func `progress after the end is ignored`() {
        let flow = flow(FakeReceiveCore())
        flow.handle(.ask(asked(items: [file("a")])))
        flow.answer(1, accept: true)
        flow.handle(progress(1, 50))
        flow.handle(end(1, "done", files: ["/x/Inbox/a"]))
        let result = flow.shown
        var changes: [ReceiveFlow.Change] = []
        flow.onChange = { changes.append($0) }
        flow.handle(progress(1, 80))
        #expect(flow.ring == nil)
        #expect(flow.shown == result)
        #expect(changes.isEmpty)
    }

    @Test func `the ring and the view follow the transfer on show`() {
        let flow = flow(FakeReceiveCore())
        flow.handle(.autoAccepted(asked(id: 1, items: [file("a")])))
        flow.handle(.autoAccepted(asked(id: 2, items: [file("b")])))
        flow.handle(progress(2, 90))
        #expect(flow.ring == 0)
        #expect(phase(flow)?.meter == nil)
        flow.handle(progress(1, 10))
        #expect(flow.ring == 0.1)
    }

    @Test func `receive progress goes into the view on show`() {
        let empty = TransferView(model: .sample(.receiving(summary: "s")))
        let first = SendModel.sample(.receiving(summary: "s", meter: .sample))
        #expect(!empty.takes(first), "the bar comes with the first progress")
        let view = TransferView(model: first)
        var next = SendMeter.sample
        next.bytesDone += 1
        #expect(view.takes(.sample(.receiving(summary: "s", meter: next))))
        #expect(!view.takes(.sample(.received(summary: "s", folder: nil))))
        #expect(first.ring == SendMeter.sample.fraction)
        #expect(SendModel.sample(.receiving(summary: "s")).ring == 0)
        #expect(first.detail == UIString.transferReceivingFile(file: PeerText("IMG_2841.jpg").text))
        #expect(
            SendModel.sample(.receiving(summary: "s", meter: SendMeter(bytesDone: 1, bytesTotal: 2)))
                .detail == UIString.transferReceivingFile(file: "s"))
    }

    @Test func `an Ask is answered once`() {
        let core = FakeReceiveCore()
        let flow = flow(core)
        flow.handle(.ask(asked(items: [file("a")])))
        flow.answer(1, accept: true)
        flow.answer(1, accept: false)
        flow.answer(9, accept: true)
        #expect(core.answers.count == 1)
    }

    @Test func `Decline leaves nothing, and its ending changes nothing`() {
        let core = FakeReceiveCore()
        let flow = flow(core)
        flow.handle(.ask(asked(items: [file("a")])))
        flow.answer(1, accept: false)
        #expect(core.answers.first?.accept == false)
        #expect(flow.shown == nil)
        var changes = 0
        flow.onChange = { _ in changes += 1 }
        flow.handle(end(1, "declined"))
        #expect(changes == 0)
        #expect(flow.shown == nil)
    }

    @Test func `done names the folder`() {
        let flow = flow(FakeReceiveCore())
        flow.handle(.ask(asked(items: [file("a")])))
        flow.answer(1, accept: true)
        var changes: [ReceiveFlow.Change] = []
        flow.onChange = { changes.append($0) }
        flow.handle(end(1, "done", files: ["/x/Inbox/a"]))
        #expect(phase(flow) == .received(summary: ItemKind.summary([.file]), folder: "Inbox"))
        #expect(changes == [.attention])
        #expect(flow.ring == nil)
        flow.dismiss()
        #expect(flow.shown == nil)
    }

    @Test func `a new folder leaves what already started`() {
        let flow = ReceiveFlow()
        flow.folder = ReceiveFolder(path: "/x/Inbox")
        flow.handle(.ask(asked(id: 1, items: [file("a")])))
        flow.handle(.autoAccepted(asked(id: 2, items: [file("b")])))
        flow.folder = ReceiveFolder(path: "/x/Later")
        flow.answer(1, accept: true)
        flow.handle(.ended(TransferEnd(id: 1, direction: "receive", state: "done", files: ["/x/Inbox/a"])))
        #expect(phase(flow) == .received(summary: ItemKind.summary([.file]), folder: "Inbox"))
        #expect(flow.shownFolder.path == "/x/Inbox")
        flow.dismiss()
        flow.handle(.ended(TransferEnd(id: 2, direction: "receive", state: "done", files: ["/x/Inbox/b"])))
        #expect(flow.shownFolder.path == "/x/Inbox")
        flow.dismiss()

        flow.handle(.autoAccepted(asked(id: 3, items: [file("c")])))
        flow.handle(.ended(TransferEnd(id: 3, direction: "receive", state: "done", files: ["/x/Later/c"])))
        #expect(phase(flow) == .received(summary: ItemKind.summary([.file]), folder: "Later"))
    }

    @Test func `only text has no folder to open`() {
        let flow = flow(FakeReceiveCore())
        flow.handle(.ask(asked(items: [text(preview: "")])))
        flow.answer(1, accept: true)
        flow.handle(end(1, "done", files: []))
        #expect(phase(flow) == .received(summary: ItemKind.summary([.text]), folder: nil))
    }

    @Test func `accepted text reaches the clipboard and the result says so`() {
        let flow = flow(FakeReceiveCore())
        var copied: [String] = []
        flow.copyText = {
            copied.append($0)
            return true
        }
        flow.handle(.ask(asked(items: [text(preview: "")])))
        flow.answer(1, accept: true)
        #expect(copied.isEmpty)
        flow.handle(end(1, "done", files: [], texts: ["merhaba"]))
        #expect(copied == ["merhaba"])
        #expect(phase(flow) == .received(summary: ItemKind.summary([.text]), folder: nil, copied: true))
    }

    @Test func `an accepted picture reaches the clipboard as it came`() {
        let flow = flow(FakeReceiveCore())
        var copied: [Data] = []
        flow.copyImage = {
            copied.append($0)
            return true
        }
        flow.copyText = { _ in
            Issue.record("a picture is never copied as text")
            return false
        }
        flow.handle(.ask(asked(items: [IncomingAsk.Item(kind: "image")])))
        #expect(flow.asks.first?.summary == ItemKind.summary([.image]))
        flow.answer(1, accept: true)
        let png = Data([0x89, 0x50, 0x4E, 0x47])
        flow.handle(
            .ended(
                TransferEnd(
                    id: 1, direction: "receive", state: "done", files: [], image: 4, imageData: png)))
        #expect(copied == [png])
        #expect(phase(flow) == .received(summary: ItemKind.summary([.image]), folder: nil, copied: true))
    }

    @Test func `a picture whose bytes came too late is not reported as copied`() {
        let flow = flow(FakeReceiveCore())
        flow.copyImage = { _ in
            Issue.record("nothing to copy")
            return true
        }
        flow.handle(.autoAccepted(asked(items: [IncomingAsk.Item(kind: "image")])))
        flow.handle(.ended(TransferEnd(id: 1, direction: "receive", state: "done", image: 4)))
        #expect(phase(flow) == .received(summary: ItemKind.summary([.image]), folder: nil))
    }

    @Test func `an ended with a picture decodes its size and no bytes`() {
        let event = CoreEvent(
            json: #"{"event":"ended","id":3,"direction":"receive","state":"done","image":1234}"#)
        #expect(event == .ended(TransferEnd(id: 3, direction: "receive", state: "done", image: 1234)))
    }

    @Test func `several texts stay whole, a line apart`() {
        let flow = flow(FakeReceiveCore())
        var copied: [String] = []
        flow.copyText = {
            copied.append($0)
            return true
        }
        flow.handle(.ask(asked(items: [text(preview: ""), text(preview: "")])))
        flow.answer(1, accept: true)
        flow.handle(end(1, "done", texts: ["one", "two"]))
        #expect(copied == ["one\ntwo"])
    }

    @Test func `auto-accepted text is copied too`() {
        let flow = flow(FakeReceiveCore())
        var copied: [String] = []
        flow.copyText = {
            copied.append($0)
            return true
        }
        flow.handle(.autoAccepted(asked(items: [text(preview: "")])))
        flow.handle(end(1, "done", texts: ["t"]))
        #expect(copied == ["t"])
    }

    @Test func `a clipboard that refuses is not reported as copied`() {
        let flow = flow(FakeReceiveCore())
        flow.copyText = { _ in false }
        flow.handle(.ask(asked(items: [text(preview: "")])))
        flow.answer(1, accept: true)
        flow.handle(end(1, "done", texts: ["t"]))
        #expect(phase(flow) == .received(summary: ItemKind.summary([.text]), folder: nil))
    }

    @Test(arguments: ["failed", "cancelled", "declined", "timed_out"])
    func `only a finished transfer touches the clipboard`(state: String) {
        let flow = flow(FakeReceiveCore())
        var copied = 0
        flow.copyText = { _ in
            copied += 1
            return true
        }
        flow.handle(.ask(asked(items: [text(preview: "")])))
        flow.answer(1, accept: true)
        flow.handle(end(1, state, texts: ["t"], urls: ["https://a.example/"]))
        #expect(copied == 0)
        #expect(!flow.showsLink)
    }

    @Test func `an unasked ending reaches neither the clipboard nor a person`() {
        let flow = flow(FakeReceiveCore())
        var copied = 0
        flow.copyText = { _ in
            copied += 1
            return true
        }
        flow.handle(end(7, "done", texts: ["t"], urls: ["https://a.example/"]))
        #expect(copied == 0)
        #expect(flow.shown == nil)
    }

    private func linkFlow(_ urls: [String], files: [String]? = nil) -> (ReceiveFlow, Clock) {
        let clock = Clock()
        let flow = flow(FakeReceiveCore())
        flow.now = { clock.time }
        flow.handle(.ask(asked(items: urls.map(link))))
        clock.time += ReceiveFlow.readingTime
        flow.press(1, accept: true)
        flow.handle(end(1, "done", files: files, urls: urls))
        return (flow, clock)
    }

    @Test func `a link waits for a press, and not a press that was already coming`() {
        let (flow, clock) = linkFlow(["https://a.example/x"])
        #expect(phase(flow)?.link?.plain == "https://a.example/x")
        #expect(flow.openLink() == nil)
        #expect(flow.showsLink)
        clock.time += ReceiveFlow.readingTime
        #expect(flow.openLink()?.host == "a.example")
        #expect(!flow.showsLink)
        #expect(phase(flow)?.link == nil)
        #expect(flow.openLink() == nil)
    }

    @Test func `links open one at a time, each after its own wait`() {
        let (flow, clock) = linkFlow(["https://a.example/", "https://b.example/"])
        clock.time += ReceiveFlow.readingTime
        #expect(flow.openLink()?.host == "a.example")
        #expect(phase(flow)?.link?.plain == "https://b.example/")
        #expect(flow.openLink() == nil)
        clock.time += ReceiveFlow.readingTime
        #expect(flow.openLink()?.host == "b.example")
    }

    @Test func `two equal links still wait for each other`() {
        let (flow, clock) = linkFlow(["https://a.example/", "https://a.example/"])
        clock.time += ReceiveFlow.readingTime
        #expect(flow.openLink() != nil)
        #expect(flow.openLink() == nil)
    }

    @Test func `a close keeps a link, and gives up anything else`() {
        let (flow, clock) = linkFlow(["https://a.example/"])
        #expect(!flow.linkKept)
        flow.panelClosed()
        #expect(flow.linkKept)
        #expect(flow.shown != nil)
        clock.time += ReceiveFlow.readingTime
        #expect(flow.openLink() != nil)
        #expect(!flow.linkKept)
        flow.panelClosed()
        #expect(flow.shown == nil)
    }

    @Test func `an Ask stands in front of a kept link`() {
        let (flow, _) = linkFlow(["https://a.example/"])
        flow.panelClosed()
        flow.handle(.ask(asked(id: 2, items: [file("b")])))
        #expect(!flow.linkKept)
    }

    @Test func `a link that comes back waits again`() {
        let (flow, clock) = linkFlow(["https://a.example/"])
        clock.time += ReceiveFlow.readingTime
        flow.linkReturned()
        #expect(flow.openLink() == nil)
        clock.time += ReceiveFlow.readingTime
        #expect(flow.openLink() != nil)
    }

    @Test func `the wait starts when a link comes up, not when its transfer ended`() {
        let (flow, clock) = linkFlow(["https://a.example/"])
        clock.time += ReceiveFlow.readingTime
        flow.handle(.ask(asked(id: 2, items: [file("b")])))
        #expect(flow.openLink() == nil, "an Ask covers the link")
        flow.answer(2, accept: false)
        #expect(flow.openLink() == nil, "it just came back")
        clock.time += ReceiveFlow.readingTime
        #expect(flow.openLink() != nil)
    }

    @Test(arguments: [
        "ftp://a.example/", "file:///etc/passwd", "javascript:alert(1)", "http://", "not a link",
        // Each reads as one host and opens another.
        "https://good.example\\@evil.example/",
        "https://accounts.example.com\\login-session-verify@evil.example/",
        "https://good.example@evil.example/",
        "https://user:pw@evil.example/",
        "https://good.example\\path",
        "https://accounts.example.com\u{2215}login.evil.example",
        "https://\u{430}pple.com/",
    ])
    func `only a web link gets an Open button`(link: String) {
        #expect(ReceivedLink(link) == nil)
    }

    @Test func `a link shows left to right with its host in view`() throws {
        let long = "https://example.com/" + String(repeating: "a", count: 200)
        let shown = try #require(ReceivedLink(long)).shown
        #expect(shown.plain.hasPrefix("https://example.com/"))
        #expect(shown.plain.count < long.count)
        #expect(try #require(ReceivedLink("HTTPS://A.example/")).url.host == "A.example")
    }

    @Test func `a failure states its reason`() {
        let flow = flow(FakeReceiveCore())
        flow.handle(.ask(asked(items: [file("a")])))
        flow.answer(1, accept: true)
        flow.handle(end(1, "failed", reason: "connection"))
        #expect(phase(flow) == .failed(reason: UIString.failedConnection.text, canRetry: false))
    }

    @Test func `no space names what the Ask needed`() {
        let flow = flow(FakeReceiveCore())
        flow.handle(.ask(asked(size: 24_600_000, items: [file("a")])))
        flow.answer(1, accept: true)
        flow.handle(end(1, "failed", reason: "insufficient_storage"))
        let size = LocaleFormat.size(24_600_000)
        #expect(
            phase(flow)
                == .failed(reason: UIString.failedInsufficientStorage(size: size), canRetry: false))
    }

    @Test func `the sender's cancel says so, and mine says nothing`() {
        let core = FakeReceiveCore()
        let flow = flow(core)
        flow.handle(.ask(asked(items: [file("a")])))
        flow.answer(1, accept: true)
        flow.handle(end(1, "cancelled", reason: "user"))
        #expect(
            phase(flow)
                == .stopped(message: UIString.endedCancelled.text, summary: ItemKind.summary([.file])))
        flow.dismiss()

        flow.handle(.ask(asked(id: 2, items: [file("a")])))
        flow.answer(2, accept: true)
        flow.cancel()
        #expect(core.cancelled == [2])
        flow.handle(end(2, "cancelled", reason: "user"))
        #expect(flow.shown == nil)
    }

    @Test func `a version mismatch is a failure`() {
        let flow = flow(FakeReceiveCore())
        flow.handle(.ask(asked(items: [file("a")])))
        flow.answer(1, accept: true)
        flow.handle(end(1, "cancelled", reason: "version"))
        #expect(phase(flow) == .failed(reason: UIString.failedVersion.text, canRetry: false))
    }

    @Test func `an Ask that runs out or is taken back just goes`() {
        for state in ["timed_out", "cancelled", "failed"] {
            let flow = flow(FakeReceiveCore())
            flow.handle(.ask(asked(items: [file("a")])))
            var changes: [ReceiveFlow.Change] = []
            flow.onChange = { changes.append($0) }
            flow.handle(end(1, state))
            #expect(flow.shown == nil)
            #expect(changes == [.gone])
        }
    }

    @Test func `an ending nobody was asked about reaches no one`() {
        let flow = flow(FakeReceiveCore())
        var changes = 0
        flow.onChange = { _ in changes += 1 }
        flow.handle(end(9, "failed", reason: "insufficient_storage"))
        #expect(changes == 0)
        #expect(flow.shown == nil)
    }

    @Test func `a send's events pass by`() {
        let flow = flow(FakeReceiveCore())
        flow.handle(.ask(asked(items: [file("a")])))
        flow.handle(end(1, "done", direction: "send"))
        #expect(flow.asks.count == 1)
    }

    @Test func `Asks wait their turn, oldest first`() {
        let flow = flow(FakeReceiveCore())
        flow.handle(.ask(asked(id: 1, items: [file("a")])))
        flow.handle(.ask(asked(id: 2, items: [file("a")])))
        guard case .incoming(let first) = flow.shown else {
            Issue.record("no ask on show")
            return
        }
        #expect(first.id == 1)
        flow.answer(1, accept: false)
        guard case .incoming(let second) = flow.shown else {
            Issue.record("no ask on show")
            return
        }
        #expect(second.id == 2)
    }

    @Test func `an Ask goes before what is running`() {
        let flow = flow(FakeReceiveCore())
        flow.handle(.ask(asked(id: 1, items: [file("a")])))
        flow.answer(1, accept: true)
        flow.handle(.ask(asked(id: 2, items: [file("a")])))
        guard case .incoming = flow.shown else {
            Issue.record("no ask on show")
            return
        }
    }

    @Test func `auto-accept runs with nobody asked`() {
        let core = FakeReceiveCore()
        let flow = flow(core)
        var changes: [ReceiveFlow.Change] = []
        flow.onChange = { changes.append($0) }
        flow.handle(.autoAccepted(asked(items: [file("a")])))
        #expect(core.answers.isEmpty)
        #expect(changes == [.quiet])
        #expect(flow.ring == 0)
        flow.handle(end(1, "done", files: ["/x/Inbox/a"]))
        #expect(changes == [.quiet, .attention])
    }

    @Test func `a double click answers the Ask it was meant for and not the next`() {
        let core = FakeReceiveCore()
        let flow = flow(core)
        var clock: TimeInterval = 100
        flow.now = { clock }
        flow.handle(.ask(asked(id: 1, items: [file("a")])))
        flow.handle(.ask(asked(id: 2, items: [file("b")])))
        clock += ReceiveFlow.readingTime
        flow.press(1, accept: true)
        flow.press(2, accept: true)
        #expect(core.answers.map(\.id) == [1])
        clock += ReceiveFlow.readingTime
        flow.press(2, accept: true)
        #expect(core.answers.map(\.id) == [1, 2])
    }

    @Test func `a withdrawn Ask puts no other under a waiting cursor`() {
        let core = FakeReceiveCore()
        let flow = flow(core)
        var clock: TimeInterval = 100
        flow.now = { clock }
        flow.handle(.ask(asked(id: 1, items: [file("a")])))
        flow.handle(.ask(asked(id: 2, items: [file("b")])))
        clock += 30
        flow.handle(end(1, "cancelled"))
        flow.press(2, accept: true)
        #expect(core.answers.isEmpty)
    }

    @Test func `a press answers only the Ask on show, and a notification answers any`() {
        let core = FakeReceiveCore()
        let flow = flow(core)
        var clock: TimeInterval = 100
        flow.now = { clock }
        flow.handle(.ask(asked(id: 1, items: [file("a")])))
        flow.handle(.ask(asked(id: 2, items: [file("b")])))
        clock += 30
        flow.press(2, accept: true)
        #expect(core.answers.isEmpty)
        flow.answer(2, accept: true)
        #expect(core.answers.map(\.id) == [2])
    }

    @Test func `the next result waits behind the one on show`() {
        let flow = flow(FakeReceiveCore())
        flow.handle(.ask(asked(id: 1, items: [file("a")])))
        flow.handle(.ask(asked(id: 2, items: [file("a")])))
        flow.answer(1, accept: true)
        flow.answer(2, accept: true)
        flow.handle(end(1, "failed", reason: "connection"))
        flow.handle(end(2, "failed", reason: "connection"))
        flow.dismiss()
        #expect(flow.hasResult)
    }

    @Test func `Downloads goes by its own word`() {
        let folder = ReceiveFolder(path: "/u/Downloads", downloads: "/u/Downloads")
        #expect(folder.name == UIString.doneDownloads.text)
        #expect(ReceiveFolder(path: "/u/Inbox", downloads: "/u/Downloads").name == "Inbox")
    }
}

@Suite struct AskResponseTests {
    private let info = AskResponse.info(id: 5, launch: "run")

    private func response(_ action: String, launch: String = "run") -> AskResponse? {
        AskResponse(action: action, info: info, launch: launch, defaultAction: "default")
    }

    @Test func `each button answers`() {
        #expect(response(AskResponse.acceptAction) == .answer(id: 5, accept: true))
        #expect(response(AskResponse.declineAction) == .answer(id: 5, accept: false))
    }

    @Test func `the notification itself opens the panel`() {
        #expect(response("default") == .open)
    }

    @Test func `a notification of an earlier run does nothing`() {
        #expect(response(AskResponse.acceptAction, launch: "other") == nil)
    }

    @Test func `anything else does nothing`() {
        #expect(response("dismiss") == nil)
    }

    @Test func `the category has the panel's two actions`() {
        let category = UserNotifier.category
        #expect(category.identifier == AskResponse.category)
        #expect(category.actions.map(\.title) == [UIString.incomingDecline.text, UIString.incomingAccept.text])
    }

    @Test func `Accept needs an unlocked Mac`() throws {
        let accept = try #require(UserNotifier.category.actions.last)
        #expect(accept.options.contains(.authenticationRequired))
    }

    @Test func `the notification says who and what`() {
        let content = UserNotifier.content(for: .sampleUnpaired, info: info)
        #expect(content.title == "MASAÜSTÜ-PC")
        #expect(content.body == UIString.incomingWantsToSend(summary: IncomingModel.sampleUnpaired.summary))
        #expect(content.subtitle == IncomingModel.sampleUnpaired.sizeLine())
        #expect(content.categoryIdentifier == AskResponse.category)
    }

    @Test func `a notification carries the panel's warning`() {
        let content = UserNotifier.content(for: .sampleShortText, info: info)
        #expect(content.body.contains(UIString.incomingTextUnseen.text))
    }
}

@Suite struct IncomingViewTests {
    private func buttons(_ view: NSView) -> [ActionButton] {
        view.subviews.compactMap { $0 as? ActionButton }
    }

    @Test func `the plain state has the sketch's height`() {
        #expect(IncomingView(model: .sample).frame.size == NSSize(width: 340, height: 126))
    }

    @Test func `Decline comes first and Accept is the primary`() {
        let view = IncomingView(model: .sample)
        #expect(
            buttons(view).map { $0.accessibilityLabel() }
                == [UIString.incomingDecline.text, UIString.incomingAccept.text])
        #expect(buttons(view)[0].frame.width == 152)
    }

    @Test func `the buttons answer for this Ask`() {
        var answered: [(UInt64, Bool)] = []
        var actions = PanelActions.inert
        actions.accept = { answered.append(($0, true)) }
        actions.decline = { answered.append(($0, false)) }
        let view = IncomingView(model: .sampleText, actions: actions)
        buttons(view)[0].onPress?()
        buttons(view)[1].onPress?()
        #expect(answered.map(\.0) == [3, 3])
        #expect(answered.map(\.1) == [false, true])
    }

    @Test func `the warning takes room of its own`() {
        let plain = IncomingModel(
            id: 1, sender: PeerText("P"), summary: "s", totalSize: 1, icon: .text)
        let bare = IncomingView(model: plain).frame.height
        #expect(IncomingView(model: .sampleShortText).frame.height >= bare + 10 + 17)
    }

    @Test func `a peer's line stops at three lines`() {
        let one = IncomingView(model: .sampleUnpaired).frame.height
        let three = IncomingView(model: .sampleText).frame.height
        #expect(one == CGFloat(166))
        #expect(three == CGFloat(201))
        let huge = IncomingModel(
            id: 9, sender: PeerText("P"), summary: "s", totalSize: 1,
            line: PeerText(String(repeating: "word ", count: 4_000)))
        #expect(IncomingView(model: huge).frame.height == three)
    }

    @Test func `everything sits on whole points`() {
        for model in [IncomingModel.sample, .sampleShortText, .sampleText, .sampleLink, .sampleUnpaired] {
            let view = IncomingView(model: model)
            #expect(view.frame.height == view.frame.height.rounded())
            for child in view.subviews {
                #expect(child.frame.minY == child.frame.minY.rounded(), "\(child)")
            }
        }
    }

    @Test func `a result says what happened to everything`() {
        func detail(_ folder: String?, _ copied: Bool) -> String {
            SendModel.sample(.received(summary: "s", folder: folder, copied: copied)).detail
        }
        #expect(detail("f", false) == UIString.doneInFolder(folder: "f"))
        #expect(detail("f", true) == UIString.doneInFolderTextCopied(folder: "f"))
        #expect(detail(nil, true) == UIString.doneTextCopied.text)
        #expect(detail(nil, false) == SendModel.samplePeer.name.text)
    }

    @Test func `a link sits in a well, and Open is the press that takes it`() {
        var opened = 0
        var actions = PanelActions.inert
        actions.openLink = { opened += 1 }
        let plain = TransferView(model: .sample(.received(summary: "s", folder: nil)))
        let view = TransferView(
            model: .sample(.received(summary: "s", folder: nil, link: ReceivedLink.sample.shown)),
            actions: actions)
        #expect(view.frame.height >= plain.frame.height + 10 + 17)
        #expect(view.frame.height == view.frame.height.rounded())
        #expect(view.accessibilityLabel()?.contains("example.com") == true)
        buttons(view).last?.onPress?()
        #expect(opened == 1)
    }

    /// A rect of exactly the measured width drew "Aç" as an ellipsis, which no test of the label
    /// can see. An ellipsis is a few pixels tall, and letters are not.
    @Test(arguments: ["Aç", "Open"])
    func `a short title draws in full`(title: String) throws {
        let frame = NSRect(x: 0, y: 0, width: 150, height: 34)
        let button = ActionButton(frame: frame, title: title, primary: true)
        let pixels = Pixels(try #require(PanelRenderer.bitmap(of: button)))
        let fill = pixels[20, 34]
        let rows = (0..<pixels.height).filter { y in
            (40..<(pixels.width - 40)).contains { pixels[$0, y] != fill }
        }
        #expect(rows.count > 12)
    }

    @Test func `the done state offers the folder only when there is one`() {
        func titles(_ phase: SendPhase) -> [String?] {
            buttons(TransferView(model: .sample(phase))).map { $0.accessibilityLabel() }
        }
        #expect(
            titles(.received(summary: "s", folder: nil, link: ReceivedLink.sample.shown))
                == [UIString.doneClose.text, UIString.doneOpenLink.text])
        #expect(
            titles(.received(summary: "s", folder: "f", link: ReceivedLink.sample.shown))
                == [UIString.doneClose.text, UIString.doneOpenFolder.text, UIString.doneOpenLink.text])
        #expect(
            titles(.received(summary: "s", folder: "f"))
                == [UIString.doneClose.text, UIString.doneOpenFolder.text])
        #expect(titles(.received(summary: "s", folder: nil)) == [UIString.doneClose.text])
        #expect(titles(.receiving(summary: "s")) == [UIString.transferCancel.text])
    }

    @Test func `the preview reaches the tile`() throws {
        let plain = try #require(
            PanelRenderer.bitmap(
                of: IncomingView(
                    model: IncomingModel(
                        id: 1, sender: PeerText("P"), summary: "s", totalSize: 1, tiles: 3))))
        let image = try #require(PanelRenderer.bitmap(of: IncomingView(model: .sample)))
        let (a, b) = (Pixels(plain), Pixels(image))
        // The middle of the front tile: x 14 + 24, y 14 + 10 + 24, doubled.
        #expect(a[76, 96] != b[76, 96])
    }
}

extension PanelActions {
    /// Controls that do nothing, for a test to fill in.
    static var inert: PanelActions {
        PanelActions(
            select: { _ in },
            chooseFile: {},
            sendClipboard: {},
            drop: { _ in false },
            statusDrop: { _ in false },
            canDrop: { false },
            cancel: {},
            retry: {},
            dismiss: {},
            accept: { _ in },
            decline: { _ in },
            openFolder: {},
            openLink: {})
    }
}
