import COsprey
import Foundation

/// Where a send goes, as discovery and the look-up found it.
struct SendDestination: Equatable {
    let host: String
    let port: UInt16
    let deviceID: String
    /// The look-up's `heif`. It only decides whether photos convert, so a peer gains nothing by
    /// claiming either value.
    let heif: Bool
}

/// The part of the core a send uses. `--self-test` and the tests put a stand-in here, because
/// neither may start the real core.
protocol SendCore: AnyObject {
    func destination(of id: String) -> SendDestination?
    func send(_ request: SendRequest) -> Result<UInt64, CoreDevice.Failure>
    func cancel(_ id: UInt64)
}

/// Bytes moved so far.
struct SendMeter: Equatable {
    var bytesDone: UInt64
    var bytesTotal: UInt64
    var file: PeerText?
    var secondsLeft: UInt64?

    var fraction: Double {
        bytesTotal == 0 ? 0 : min(Double(bytesDone) / Double(bytesTotal), 1)
    }
}

enum SendPhase: Equatable {
    case preparing
    /// Photos turn into JPEGs for a receiver with no HEIF, before its Ask, so only this side
    /// ever sees this.
    case converting(done: Int, total: Int)
    /// The core has no event for an accept, so this lasts until the first progress.
    case waiting
    case moving(SendMeter)
    case sent(summary: String)
    /// Receiving. There is no meter until the core's first `progress`, which comes after the
    /// accept.
    case receiving(summary: String, meter: SendMeter? = nil)
    /// `folder` is the name to show, and nil when only text or links came. `copied` says text
    /// reached the clipboard, and `link` is the link that waits for a press.
    case received(summary: String, folder: String?, copied: Bool = false, link: PeerText? = nil)
    /// Declined, timed out or cancelled by the other side: nothing went wrong to try again.
    case stopped(message: String, summary: String)
    case failed(reason: String, canRetry: Bool)

    /// How full the bar is, and nil when the view has no bar.
    var fraction: Double? {
        switch self {
        case .converting(let done, let total): return total == 0 ? 0 : Double(done) / Double(total)
        case .moving(let meter): return meter.fraction
        case .receiving(_, let meter): return meter?.fraction
        default: return nil
        }
    }

    /// The numbers under the bar, in either direction.
    var meter: SendMeter? {
        switch self {
        case .moving(let meter): return meter
        case .receiving(_, let meter): return meter
        default: return nil
        }
    }

    /// The link a received result has on show.
    var link: PeerText? {
        if case .received(_, _, _, let link) = self {
            return link
        }
        return nil
    }

    /// True until a result is on show.
    var isActive: Bool {
        switch self {
        case .preparing, .converting, .waiting, .moving, .receiving: return true
        case .sent, .received, .stopped, .failed: return false
        }
    }
}

struct SendModel: Equatable {
    let device: Device
    var phase: SendPhase

    /// Progress for the status item, and nil when no ring should show.
    var ring: Double? {
        switch phase {
        case .preparing, .converting, .waiting: return 0
        case .moving(let meter): return meter.fraction
        case .receiving(_, let meter): return meter?.fraction ?? 0
        case .sent, .received, .stopped, .failed: return nil
        }
    }
}

/// One outgoing transfer at a time, from a choice of items to its result. A drop during a
/// transfer is refused instead of queued, because the panel shows one.
final class SendFlow {
    private struct Attempt {
        /// What a person chose, never a temp copy, because a retry converts again.
        var items: SendItems
        let device: Device
        var media = PreparedMedia(paths: [])
    }

    weak var core: SendCore?
    /// Where converted copies wait. Tests put their own folder here.
    var tempRoot = MediaConversion.tempRoot
    /// Nil when nothing is on show.
    private(set) var model: SendModel? {
        didSet {
            if model != oldValue {
                onChange?()
            }
        }
    }
    var onChange: (() -> Void)?
    private var attempt: Attempt?
    private var transfer: UInt64?
    private var summary = ""
    /// A person pressed Cancel, so a cancelled ending needs no message.
    private var cancelling = false
    /// Tells a finished preparation from the one a Cancel or a new send replaced.
    private var run = 0
    private var preparation: Task<Void, Never>?

    var isActive: Bool { model?.phase.isActive ?? false }

    func start(_ items: SendItems, to device: Device) {
        guard !isActive else { return }
        attempt = Attempt(items: items, device: device)
        run += 1
        let current = run
        cancelling = false
        transfer = nil
        model = SendModel(device: device, phase: .preparing)
        // A device that left converts nothing, and `send` then says it left.
        let heif = core?.destination(of: device.id)?.heif ?? true
        let root = tempRoot
        preparation = Task {
            let (media, kinds, preview, image) = await Self.prepare(items, heif: heif, root: root) {
                done, total in
                guard current == self.run else { return }
                self.model?.phase = .converting(done: done, total: total)
            }
            guard current == run else {
                media.discard()
                return
            }
            attempt?.media = media
            summary = ItemKind.summary(kinds)
            if items.image != nil, image == nil {
                finish(.failed(reason: UIString.failedImageTooLarge.text, canRetry: false))
                return
            }
            send(preview: preview, image: image)
        }
    }

    /// Off the main thread, because all of it reads the disk. The summary and the preview come
    /// from what really goes, so a Live Photo counts as one photo. A clipboard picture becomes
    /// its PNG here, with its preview, or nil when ImageIO cannot read it.
    @concurrent
    private nonisolated static func prepare(
        _ items: SendItems,
        heif: Bool,
        root: URL,
        progress: @escaping @MainActor @Sendable (Int, Int) -> Void
    ) async -> (PreparedMedia, [ItemKind], Data?, Data?) {
        if let image = items.image {
            let picture = MediaPreview.picture(image)
            return (PreparedMedia(paths: []), ItemKind.all(in: items), picture?.preview, picture?.png)
        }
        let media = await MediaConversion.prepare(
            items.paths, receiverReadsHEIF: heif, root: root, progress: progress)
        var sent = items
        sent.paths = media.paths
        return (media, ItemKind.all(in: sent), await MediaPreview.first(of: media.paths), nil)
    }

    private func send(preview: Data?, image: Data? = nil) {
        guard let attempt else { return }
        guard let destination = core?.destination(of: attempt.device.id), let core else {
            // The device left while this was preparing.
            finish(.failed(reason: UIString.failedConnection.text, canRetry: true))
            return
        }
        let items = attempt.items
        let paths = attempt.media.paths
        let request = SendRequest(
            host: destination.host,
            port: destination.port,
            deviceID: destination.deviceID,
            paths: paths.isEmpty ? nil : paths,
            texts: items.texts.isEmpty ? nil : items.texts,
            urls: items.urls.isEmpty ? nil : items.urls,
            previewJPEG: preview?.base64EncodedString(),
            image: image?.base64EncodedString())
        switch core.send(request) {
        case .success(let id):
            transfer = id
            model?.phase = .waiting
        case .failure(let failure) where failure.code == OSPREY_ERR_ARGUMENT && !items.urls.isEmpty:
            // Only the core knows the whole rule for a link. What it refuses is still text.
            self.attempt?.items = SendItems(texts: items.texts + items.urls)
            send(preview: preview)
        case .failure(let failure) where failure.code == OSPREY_ERR_ARGUMENT && image != nil:
            // The core's header check, or a picture past its limits.
            finish(.failed(reason: UIString.failedImageTooLarge.text, canRetry: false))
        case .failure(let failure):
            finish(Self.refused(code: failure.code))
        }
    }

    /// Stops what is running. Once the core has the transfer, its `ended` event closes it.
    func cancel() {
        guard isActive else { return }
        guard let transfer else {
            run += 1
            preparation?.cancel()
            attempt = nil
            model = nil
            return
        }
        cancelling = true
        core?.cancel(transfer)
    }

    func retry() {
        guard case .failed(_, canRetry: true) = model?.phase, let attempt else { return }
        model = nil
        start(attempt.items, to: attempt.device)
    }

    /// Close, or the panel going away, after a result.
    func dismiss() {
        guard !isActive else { return }
        attempt = nil
        model = nil
    }

    func handle(_ event: CoreEvent) {
        switch event {
        case .progress(let progress) where progress.id == transfer:
            model?.phase = .moving(
                SendMeter(
                    bytesDone: progress.bytesDone,
                    bytesTotal: progress.bytesTotal,
                    file: progress.currentName.map { PeerText($0) },
                    secondsLeft: progress.secondsLeft))
        case .ended(let end) where end.id == transfer:
            transfer = nil
            discardMedia()
            guard let device = model?.device else { return }
            if end.state == "cancelled", end.reason != "version", cancelling {
                attempt = nil
                model = nil
            } else {
                finish(Self.phase(for: end, device: device, summary: summary))
            }
        default:
            break
        }
    }

    private func finish(_ phase: SendPhase) {
        discardMedia()
        model?.phase = phase
    }

    /// The core reads the copies until `ended`, so this waits for that or for a refusal.
    private func discardMedia() {
        attempt?.media.discard()
        attempt?.media = PreparedMedia(paths: [])
    }

    static func phase(for end: TransferEnd, device: Device, summary: String) -> SendPhase {
        let peer = device.name.forTitle
        switch end.state {
        case "done":
            return .sent(summary: summary)
        case "declined":
            return .stopped(message: UIString.endedDeclined(peer: peer.text), summary: summary)
        case "timed_out":
            return .stopped(message: UIString.endedTimedOut(peer: peer.text), summary: summary)
        case "cancelled" where end.reason == "version":
            return .failed(reason: UIString.failedVersion.text, canRetry: false)
        case "cancelled":
            return .stopped(message: UIString.endedCancelled.text, summary: summary)
        default:
            return .failed(reason: reasonText(end.reason), canRetry: true)
        }
    }

    /// The text for a reason of a failed `ended`. A code this build does not know says only
    /// that something went wrong, because a peer can reach some of these.
    static func reasonText(_ reason: String?) -> String {
        let reasons: [String: UIString] = [
            "connection": .failedConnection,
            "tls": .failedTls,
            "protocol": .failedProtocol,
            "not_accepting": .failedNotAccepting,
            "no_images": .failedNoImages,
            // `failed.insufficient_storage` names a size, which this side is not told.
            "insufficient_storage": .failedPeerStorage,
            "not_allowed": .failedNotAllowed,
            "invalid_ask": .failedInvalidAsk,
            "busy": .failedBusy,
            "ask_too_large": .failedAskTooLarge,
            "send": .failedSend,
            "receive": .failedReceive,
            "store": .failedStore,
            "ack_failed": .failedAckFailed,
        ]
        return (reason.flatMap { reasons[$0] } ?? .failedInternal).text
    }

    /// `osprey_send` said no. The same request would get the same answer.
    private static func refused(code: Int32) -> SendPhase {
        code == OSPREY_ERR_TEXT_TOO_LARGE
            ? .failed(reason: UIString.failedTextTooLarge.text, canRetry: false)
            : .failed(reason: UIString.failedInternal.text, canRetry: false)
    }
}
