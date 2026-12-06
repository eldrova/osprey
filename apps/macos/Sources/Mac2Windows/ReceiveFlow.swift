import AppKit
import UniformTypeIdentifiers

/// The part of the core receiving uses. `--self-test` and the tests put a stand-in here.
protocol ReceiveCore: AnyObject {
    func respond(toAsk id: UInt64, accept: Bool)
    func cancel(_ id: UInt64)
}

/// Where accepted files land.
struct ReceiveFolder: Equatable {
    let path: String
    /// What a person reads, which for Downloads follows the panel's language.
    let name: String

    init(path: String, downloads: String? = nil) {
        self.path = path
        name = path == downloads ? UIString.doneDownloads.text : (path as NSString).lastPathComponent
    }
}

/// What the Incoming state and its notification show. Built once, with no disk access, because
/// every path in an Ask is a peer's relative name.
struct IncomingModel: Equatable {
    let id: UInt64
    let deviceID: String
    let sender: PeerText
    let summary: String
    let totalSize: UInt64
    /// False for a peer in the 10-minute mode, which can take the name of a paired device.
    let paired: Bool
    let preview: CGImage?
    /// How many tiles the stack shows, from 1 to 3.
    let tiles: Int
    /// The front tile when there is no preview.
    let icon: Icon
    /// A text's start, a link or a single name, to judge the Ask by.
    let line: PeerText?
    /// The Ask holds nothing readable of at least one text, and accepting puts text nobody saw
    /// on the clipboard (FR-17). A person hears that first.
    let unseenText: Bool
    /// Only text, so the warning needs to say no more than that it is not on show.
    let onlyText: Bool

    init(
        id: UInt64,
        deviceID: String = "",
        sender: PeerText,
        summary: String,
        totalSize: UInt64,
        paired: Bool = true,
        preview: CGImage? = nil,
        tiles: Int = 1,
        icon: Icon = .file,
        line: PeerText? = nil,
        unseenText: Bool = false,
        onlyText: Bool = true
    ) {
        self.id = id
        self.deviceID = deviceID
        self.sender = sender
        self.summary = summary
        self.totalSize = totalSize
        self.paired = paired
        self.preview = preview
        self.tiles = tiles
        self.icon = icon
        self.line = line
        self.unseenText = unseenText
        self.onlyText = onlyText
    }

    init(_ ask: IncomingAsk) {
        let name = PeerText(ask.senderName)
        let entries = Self.topLevel(ask.items)
        let kinds = entries.map(\.kind)
        self.init(
            id: ask.id,
            deviceID: ask.deviceID,
            sender: name.plain.isEmpty ? PeerText(String(ask.deviceID.prefix(8))) : name,
            summary: ItemKind.summary(kinds),
            totalSize: ask.totalSize,
            paired: ask.trust == "paired",
            preview: ask.previewJPEG.flatMap(MediaPreview.image(fromBase64:)),
            tiles: min(max(entries.count, 1), 3),
            icon: Self.icon(of: kinds.first),
            line: Self.line(ask.items, entries: entries),
            unseenText: ask.items.contains { $0.kind == "text" && Self.readableStart(of: $0) == nil },
            onlyText: entries.count == 1)
    }

    /// The bytes `Manifest::add_text` leaves of a longer text: 256, less at most 3 for a
    /// character it would split. A peer writes this field, so a shorter one, or one that draws
    /// nothing, says nothing about the text and counts as no preview.
    private static let previewBytes = 253

    private static func readableStart(of item: IncomingAsk.Item) -> String? {
        guard let preview = item.preview, preview.utf8.count >= previewBytes else { return nil }
        return PeerText(preview).plain.isEmpty ? nil : preview
    }

    /// Enough for three lines of the widest text. A name cut at its tail loses its extension,
    /// which may be all a person has to judge the file by.
    private static let shownCharacters = 48
    private static let shownTail = 16

    static func shownName(_ name: String) -> String {
        guard name.count > shownCharacters else { return name }
        return "\(name.prefix(shownCharacters - shownTail - 1))…\(name.suffix(shownTail))"
    }

    /// A long link keeps the end of its host, since that is where it goes. The host ends at the
    /// same characters as in `wire::is_valid_url`, which refuses a backslash, so one never gets
    /// here; it ends the host too, as in a browser.
    static func shownLink(_ link: String) -> String {
        guard link.count > shownCharacters, let scheme = link.range(of: "://") else { return link }
        let rest = link[scheme.upperBound...]
        let end = rest.firstIndex { "/\\?#".contains($0) } ?? rest.endIndex
        let hostRoom = shownCharacters - shownTail
        let host = rest.distance(from: rest.startIndex, to: end) > hostRoom
            ? "…\(rest[..<end].suffix(hostRoom - 1))" : String(rest[..<end])
        let path = rest[end...]
        let pathRoom = max(shownTail, shownCharacters - host.count - scheme.upperBound.utf16Offset(in: link))
        let tail = path.count > pathRoom ? "\(path.prefix(pathRoom - 1))…" : String(path)
        return "\(link[..<scheme.upperBound])\(host)\(tail)"
    }

    private struct Entry {
        let kind: ItemKind
        var name: String?
    }

    /// An Ask lists a folder's contents one by one, so what a person sent is the distinct first
    /// components. Types come from the name, since nothing is on this disk yet.
    private static func topLevel(_ items: [IncomingAsk.Item]) -> [Entry] {
        var entries: [Entry] = []
        var folders = Set<Substring>()
        var extensions: [String: ItemKind] = [:]
        for item in items {
            switch item.kind {
            case "text": entries.append(Entry(kind: .text))
            case "url": entries.append(Entry(kind: .link))
            case "image": entries.append(Entry(kind: .image))
            default:
                guard let path = item.path else { continue }
                let parts = path.split(separator: "/", maxSplits: 1)
                guard let first = parts.first else { continue }
                if item.kind == "dir" || parts.count > 1 {
                    if folders.insert(first).inserted {
                        entries.append(Entry(kind: .folder, name: String(first)))
                    }
                } else {
                    let suffix = (path as NSString).pathExtension.lowercased()
                    let kind = extensions[suffix] ?? kind(ofExtension: suffix)
                    extensions[suffix] = kind
                    entries.append(Entry(kind: kind, name: path))
                }
            }
        }
        return entries
    }

    private static func kind(ofExtension suffix: String) -> ItemKind {
        switch MediaPreview.kind(of: UTType(filenameExtension: suffix)) {
        case .image: return .photo
        case .video: return .video
        case nil: return .file
        }
    }

    private static func icon(of kind: ItemKind?) -> Icon {
        switch kind {
        case .folder: return .folder
        case .text: return .text
        case .link: return .link
        default: return .file
        }
    }

    /// A short text has an empty preview, since a preview would hold all of it before the
    /// accept. So this tests the text, not the field. A preview is the start of something
    /// longer, so it ends in an ellipsis wherever its lines end.
    private static func line(_ items: [IncomingAsk.Item], entries: [Entry]) -> PeerText? {
        if let start = items.lazy.filter({ $0.kind == "text" }).compactMap(readableStart(of:)).first {
            return PeerText("\(start)…")
        }
        if let link = items.first(where: { $0.kind == "url" })?.content {
            return PeerText(shownLink(link), direction: .leftToRight)
        }
        guard entries.count == 1, let name = entries[0].name else { return nil }
        let line = PeerText(shownName(name), direction: .leftToRight)
        return line.plain.isEmpty ? nil : line
    }
}

/// A link that arrived, on its way to a person's click (FR-17). `wire::is_valid_url` is no URL
/// parser, so this is what decides that a browser gets it.
struct ReceivedLink: Equatable {
    static let sample = ReceivedLink(
        "https://example.com/a/rather/long/path/to/something?with=a&query=string")!

    let url: URL
    let shown: PeerText

    /// The core already refuses these links, and this holds without it: what is shown must name
    /// the host Open goes to. Foundation encodes a backslash that a browser reads as a slash, a
    /// `user@` part puts a host a person reads first in front of the real one, and a non-ASCII
    /// authority can hold a lookalike slash or letter that Foundation turns into punycode.
    init?(_ link: String) {
        let authority = link.components(separatedBy: "://").dropFirst().first?
            .split(omittingEmptySubsequences: false, whereSeparator: { "/?#".contains($0) }).first ?? ""
        guard !link.contains("\\"), authority.allSatisfy(\.isASCII),
            let url = URL(string: link), url.host() != nil,
            url.user() == nil, url.password() == nil,
            let scheme = url.scheme?.lowercased(), scheme == "http" || scheme == "https"
        else { return nil }
        self.url = url
        shown = PeerText(IncomingModel.shownLink(link), direction: .leftToRight)
    }
}

/// Every incoming transfer, from its Ask to the result a person closes. One sender can run
/// beside these, and the core allows 16 sessions, so this keeps lists. The panel shows one thing:
/// see `shown`.
final class ReceiveFlow {
    /// What the panel should do about a change.
    enum Change {
        /// Something needs a person, so the panel opens by itself.
        case attention
        case quiet
        /// An Ask or a transfer left and has nothing to say.
        case gone
    }

    private struct Transfer {
        let ask: IncomingModel
        let folder: ReceiveFolder
        var cancelling = false
        /// Nil until the core's first `progress`, which comes after the accept.
        var meter: SendMeter?

        func model(_ phase: SendPhase) -> SendModel {
            SendModel(
                device: Device(id: ask.deviceID, name: ask.sender.plain, kind: .desktop, status: .paired),
                phase: phase)
        }
    }

    /// A result a person has not closed.
    private struct Finished {
        let id: UInt64
        let model: SendModel
        let folder: ReceiveFolder
        /// One shows at a time, so a press opens the link a person can read.
        var links: [ReceivedLink]
        /// The panel closed on this, so it no longer stands in the way of a person's next send.
        var kept = false

        var shown: SendModel {
            guard case .received(let summary, let folder, let copied, _) = model.phase,
                let link = links.first
            else { return model }
            return SendModel(
                device: model.device,
                phase: .received(
                    summary: summary, folder: folder, copied: copied, link: link.shown))
        }
    }

    /// How long an Ask must be on show before the panel takes a press for it. The next Ask has
    /// its buttons in the same place, so the second click of a double click would answer an Ask
    /// nobody read, and a sender can withdraw one to put another under a waiting cursor. A link
    /// waits as long: a short transfer ends at once, with Open where Accept just was.
    static let readingTime: TimeInterval = 0.5

    weak var core: ReceiveCore?
    /// Where the next Ask lands. An earlier one keeps the folder it started with.
    var folder = ReceiveFolder(path: "")
    /// Puts accepted text on the clipboard, and says whether it got there.
    var copyText: (String) -> Bool = { _ in false }
    /// Puts an accepted picture's PNG on the clipboard as it came, and says whether it got there.
    var copyImage: (Data) -> Bool = { _ in false }
    var onChange: ((Change) -> Void)?
    /// A clock that does not move when a person sets the time.
    var now: () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }
    /// Oldest first. Each has its 60 s in the core.
    private(set) var asks: [IncomingModel] = [] {
        didSet {
            if asks.first?.id != front?.id {
                front = asks.first.map { ($0.id, now()) }
            }
            noteLink()
        }
    }
    private var front: (id: UInt64, since: TimeInterval)?
    /// Each waiting Ask's folder, since the core chose it when the Ask came.
    private var askFolders: [UInt64: ReceiveFolder] = [:]
    private var running: [Transfer] = []
    private var results: [Finished] = [] {
        didSet { noteLink() }
    }
    /// The link on show, by transfer and links left, and when it came up.
    private var linkOnShow: (id: UInt64, left: Int, since: TimeInterval)?

    /// An Ask comes first, because it runs out. A result comes before a running transfer, or it
    /// could be gone before anyone read it.
    var shown: PanelContent? {
        if let ask = asks.first {
            return .incoming(ask)
        }
        if let result = results.first {
            return .send(result.shown)
        }
        return running.first.map {
            .send($0.model(.receiving(summary: $0.ask.summary, meter: $0.meter)))
        }
    }

    var hasResult: Bool { !results.isEmpty }

    /// The folder Open Folder shows.
    var shownFolder: ReceiveFolder { results.first?.folder ?? folder }

    /// The result on show has a link left. That only a person can open, so closing the panel
    /// must not lose it.
    var showsLink: Bool { results.first?.links.isEmpty == false }

    /// The result on show outlived a panel close for its link, and an Ask is not in front of it.
    var linkKept: Bool { asks.isEmpty && showsLink && results.first?.kept == true }

    /// The panel closed with no Ask on show. A link is the one thing a close must not lose.
    func panelClosed() {
        guard !results.isEmpty else { return }
        if showsLink {
            results[0].kept = true
        } else {
            dismiss()
        }
    }

    /// A kept link came back from behind a send. That send's full-width Close was just under the
    /// cursor, so the wait starts over.
    func linkReturned() {
        linkOnShow = nil
        noteLink()
    }

    private func noteLink() {
        guard asks.isEmpty, let result = results.first, !result.links.isEmpty else {
            linkOnShow = nil
            return
        }
        if linkOnShow?.id != result.id || linkOnShow?.left != result.links.count {
            linkOnShow = (result.id, result.links.count, now())
        }
    }

    /// The ring follows the transfer the panel shows while running, and stays empty until its
    /// first `progress`.
    var ring: Double? { running.first.map { $0.meter?.fraction ?? 0 } }

    /// A press on the panel, as opposed to a notification, which stays until it is answered.
    func press(_ id: UInt64, accept: Bool) {
        guard let front, front.id == id, now() - front.since >= Self.readingTime else { return }
        answer(id, accept: accept)
    }

    func answer(_ id: UInt64, accept: Bool) {
        guard let index = asks.firstIndex(where: { $0.id == id }) else { return }
        let ask = asks.remove(at: index)
        let folder = askFolders.removeValue(forKey: id) ?? folder
        if accept {
            running.append(Transfer(ask: ask, folder: folder))
        }
        core?.respond(toAsk: id, accept: accept)
        onChange?(accept ? .quiet : .gone)
    }

    /// Cancels the transfer on show. Its `ended` event closes it.
    func cancel() {
        guard !running.isEmpty else { return }
        running[0].cancelling = true
        core?.cancel(running[0].ask.id)
    }

    /// A press on Open: gives up the link on show, for the caller to open. Too soon after the
    /// link came up, it gives nothing.
    func openLink() -> URL? {
        guard let linkOnShow, now() - linkOnShow.since >= Self.readingTime else { return nil }
        let link = results[0].links.removeFirst()
        onChange?(.quiet)
        return link.url
    }

    /// Close, on the result on show.
    func dismiss() {
        guard !results.isEmpty else { return }
        results.removeFirst()
        onChange?(.quiet)
    }

    func handle(_ event: CoreEvent) {
        switch event {
        case .ask(let ask):
            askFolders[ask.id] = folder
            asks.append(IncomingModel(ask))
            onChange?(.attention)
        case .autoAccepted(let ask):
            running.append(Transfer(ask: IncomingModel(ask), folder: folder))
            onChange?(.quiet)
        case .progress(let progress):
            progressed(progress)
        case .ended(let end) where end.direction == "receive":
            ended(end)
        default:
            break
        }
    }

    /// Only a running transfer moves. Any peer can cause events, and an id from no `ask` or
    /// `auto_accepted`, one still waiting for an answer, or one already ended is not on show here.
    /// A send's ids are the same engine's, so they never match one of these.
    private func progressed(_ progress: TransferProgress) {
        guard let index = running.firstIndex(where: { $0.ask.id == progress.id }) else { return }
        let meter = SendMeter(
            bytesDone: progress.bytesDone,
            bytesTotal: progress.bytesTotal,
            file: progress.currentName.map { PeerText($0) },
            secondsLeft: progress.secondsLeft)
        guard running[index].meter != meter else { return }
        running[index].meter = meter
        onChange?(.quiet)
    }

    /// An id from neither list is an Ask refused before anyone was asked. Any peer can cause
    /// those, so they never reach a person.
    private func ended(_ end: TransferEnd) {
        if let index = asks.firstIndex(where: { $0.id == end.id }) {
            // The 60 s ran out, or the sender stopped asking.
            asks.remove(at: index)
            askFolders[end.id] = nil
            onChange?(.gone)
        } else if let index = running.firstIndex(where: { $0.ask.id == end.id }) {
            let transfer = running.remove(at: index)
            let done = end.state == "done"
            // A picture comes alone. Its bytes are gone when the event waited, so it is not copied.
            let copied =
                done
                && (end.image == nil
                    ? copy(end.texts ?? []) : end.imageData.map { copyImage($0) } ?? false)
            if let phase = phase(for: end, of: transfer, copied: copied) {
                let links = done ? (end.urls ?? []).compactMap(ReceivedLink.init) : []
                results.append(
                    Finished(
                        id: end.id,
                        model: transfer.model(phase),
                        folder: transfer.folder,
                        links: links))
                onChange?(.attention)
            } else {
                onChange?(.gone)
            }
        }
    }

    /// Both apps send one text at a time. Text from another peer is kept whole, a line apart,
    /// because a paste takes only the first item of a clipboard with several.
    private func copy(_ texts: [String]) -> Bool {
        !texts.isEmpty && copyText(texts.joined(separator: "\n"))
    }

    private func phase(for end: TransferEnd, of transfer: Transfer, copied: Bool) -> SendPhase? {
        let summary = transfer.ask.summary
        switch end.state {
        case "done":
            return .received(
                summary: summary,
                folder: end.files?.isEmpty == false ? transfer.folder.name : nil,
                copied: copied)
        case "cancelled" where end.reason == "version":
            return .failed(reason: UIString.failedVersion.text, canRetry: false)
        case "cancelled":
            return transfer.cancelling
                ? nil : .stopped(message: UIString.endedCancelled.text, summary: summary)
        case "declined", "timed_out":
            return nil
        default:
            return .failed(reason: Self.reasonText(end.reason, ask: transfer.ask), canRetry: false)
        }
    }

    /// A receiver cannot start a transfer again, so nothing here offers to.
    static func reasonText(_ reason: String?, ask: IncomingModel) -> String {
        guard reason == "insufficient_storage" else { return SendFlow.reasonText(reason) }
        return UIString.failedInsufficientStorage(
            size: LocaleFormat.size(Int64(clamping: ask.totalSize)))
    }
}
