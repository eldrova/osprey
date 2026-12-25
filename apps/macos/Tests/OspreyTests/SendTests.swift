import AVFoundation
import AppKit
import COsprey
import ImageIO
import Testing
import UniformTypeIdentifiers

@testable import Osprey

/// Files of the tests, in a folder of this process that goes when the value does.
final class Scratch {
    let folder: URL

    init(_ name: String = #function) {
        let safe = name.filter { $0.isLetter || $0.isNumber }
        folder = FileManager.default.temporaryDirectory
            .appending(path: "osprey-send-\(getpid())-\(safe)")
        try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
    }

    deinit {
        try? FileManager.default.removeItem(at: folder)
    }

    func url(_ name: String) -> URL {
        folder.appending(path: name)
    }
}

/// Noise, the worst case for a JPEG. With `location`, the file carries GPS metadata.
private func writeImage(
    to url: URL, side: Int = 2000, type: UTType = .png, location: Bool = false, alpha: Bool = false
) throws {
    let context = try #require(
        CGContext(
            data: nil,
            width: side,
            height: side,
            bitsPerComponent: 8,
            bytesPerRow: 0,
            space: CGColorSpace(name: CGColorSpace.sRGB)!,
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
    var generator = SystemRandomNumberGenerator()
    let bytes = context.data!.assumingMemoryBound(to: UInt8.self)
    if !alpha {
        for offset in 0..<(context.bytesPerRow * side) {
            bytes[offset] = offset % 4 == 3 ? 255 : UInt8.random(in: 0...255, using: &generator)
        }
    }
    let image = try #require(context.makeImage())
    let destination = try #require(
        CGImageDestinationCreateWithURL(url as CFURL, type.identifier as CFString, 1, nil))
    let properties: [CFString: Any] =
        location
        ? [
            kCGImagePropertyGPSDictionary: [
                kCGImagePropertyGPSLatitude: 41.0,
                kCGImagePropertyGPSLatitudeRef: "N",
                kCGImagePropertyGPSLongitude: 29.0,
                kCGImagePropertyGPSLongitudeRef: "E",
            ],
            kCGImagePropertyExifDictionary: [
                kCGImagePropertyExifDateTimeOriginal: "2026:11:03 02:00:00"
            ],
        ] : [:]
    CGImageDestinationAddImage(destination, image, properties as CFDictionary)
    #expect(CGImageDestinationFinalize(destination))
}

/// A few frames, through the same framework the preview reads with.
func writeVideo(to url: URL, contentIdentifier: String? = nil) async throws {
    let writer = try AVAssetWriter(outputURL: url, fileType: .mov)
    if let contentIdentifier {
        let item = AVMutableMetadataItem()
        item.identifier = .quickTimeMetadataContentIdentifier
        item.value = contentIdentifier as NSString
        item.dataType = kCMMetadataBaseDataType_UTF8 as String
        writer.metadata = [item]
    }
    let input = AVAssetWriterInput(
        mediaType: .video,
        outputSettings: [
            AVVideoCodecKey: AVVideoCodecType.h264, AVVideoWidthKey: 64, AVVideoHeightKey: 64,
        ])
    let adaptor = AVAssetWriterInputPixelBufferAdaptor(
        assetWriterInput: input,
        sourcePixelBufferAttributes: [
            kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA,
            kCVPixelBufferWidthKey as String: 64,
            kCVPixelBufferHeightKey as String: 64,
        ])
    writer.add(input)
    #expect(writer.startWriting())
    writer.startSession(atSourceTime: .zero)
    for frame in 0..<12 {
        while !input.isReadyForMoreMediaData {
            try await Task.sleep(for: .milliseconds(5))
        }
        var buffer: CVPixelBuffer?
        CVPixelBufferPoolCreatePixelBuffer(nil, try #require(adaptor.pixelBufferPool), &buffer)
        let pixels = try #require(buffer)
        CVPixelBufferLockBaseAddress(pixels, [])
        memset(
            CVPixelBufferGetBaseAddress(pixels), Int32(frame * 20),
            CVPixelBufferGetBytesPerRow(pixels) * 64)
        CVPixelBufferUnlockBaseAddress(pixels, [])
        adaptor.append(pixels, withPresentationTime: CMTime(value: Int64(frame), timescale: 6))
    }
    input.markAsFinished()
    await writer.finishWriting()
    #expect(writer.status == .completed)
}

@Suite struct MediaPreviewTests {
    @Test func `a noisy photo fits the limit as a JPEG`() async throws {
        let scratch = Scratch()
        let url = scratch.url("noise.png")
        try writeImage(to: url)
        let jpeg = try #require(await MediaPreview.first(of: [url.path]))
        #expect(jpeg.count <= 65_536)
        #expect(jpeg.prefix(3) == Data([0xff, 0xd8, 0xff]))
        #expect(NSBitmapImageRep(data: jpeg) != nil)
    }

    @Test func `a preview carries no location`() async throws {
        let scratch = Scratch()
        let url = scratch.url("gps.jpg")
        try writeImage(to: url, side: 400, type: .jpeg, location: true)
        let original = try #require(CGImageSourceCreateWithURL(url as CFURL, nil))
        let held = CGImageSourceCopyPropertiesAtIndex(original, 0, nil) as? [CFString: Any]
        #expect(held?[kCGImagePropertyGPSDictionary] != nil, "the test file must carry it")

        let jpeg = try #require(await MediaPreview.first(of: [url.path]))
        let source = try #require(CGImageSourceCreateWithData(jpeg as CFData, nil))
        let properties = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any]
        #expect(properties?[kCGImagePropertyGPSDictionary] == nil)
        // ImageIO reports the pixel size here for any JPEG, so look for what the photo held.
        let exif = properties?[kCGImagePropertyExifDictionary] as? [CFString: Any]
        #expect(exif?[kCGImagePropertyExifDateTimeOriginal] == nil)
    }

    @Test func `a transparent image turns white, not black`() async throws {
        let scratch = Scratch()
        let url = scratch.url("clear.png")
        try writeImage(to: url, side: 64, alpha: true)
        let jpeg = try #require(await MediaPreview.first(of: [url.path]))
        let color = try #require(NSBitmapImageRep(data: jpeg)?.colorAt(x: 10, y: 10))
        #expect(color.brightnessComponent > 0.9)
    }

    @Test func `a video gives a frame`() async throws {
        let scratch = Scratch()
        let url = scratch.url("clip.mov")
        try await writeVideo(to: url)
        let jpeg = try #require(await MediaPreview.first(of: [url.path]))
        #expect(jpeg.count <= 65_536)
        #expect(jpeg.prefix(3) == Data([0xff, 0xd8, 0xff]))
    }

    @Test func `the first media among other files gives the preview`() async throws {
        let scratch = Scratch()
        let note = scratch.url("a.txt")
        try Data("x".utf8).write(to: note)
        let photo = scratch.url("b.png")
        try writeImage(to: photo, side: 32)
        #expect(await MediaPreview.first(of: [note.path, photo.path]) != nil)
        #expect(await MediaPreview.first(of: [note.path]) == nil)
    }

    @Test func `a broken image sends without a preview`() async throws {
        let scratch = Scratch()
        let url = scratch.url("broken.png")
        try Data("not an image".utf8).write(to: url)
        #expect(await MediaPreview.first(of: [url.path]) == nil)
        #expect(await MediaPreview.first(of: [scratch.url("gone.png").path]) == nil)
    }
}

@Suite struct ClipboardTests {
    private func board(_ fill: (NSPasteboard) -> Void) -> NSPasteboard {
        let board = NSPasteboard.withUniqueName()
        board.clearContents()
        fill(board)
        return board
    }

    @Test func `file URLs come first`() {
        let url = URL(fileURLWithPath: "/tmp/a b.txt") as NSURL
        let items = SendItems.clipboard(board { $0.writeObjects([url]) })
        #expect(items == SendItems(paths: ["/tmp/a b.txt"]))
    }

    @Test func `a web URL on the board is a link`() {
        let url = URL(string: "https://example.com/a?b=1")! as NSURL
        let items = SendItems.clipboard(board { $0.writeObjects([url]) })
        #expect(items == SendItems(urls: ["https://example.com/a?b=1"]))
    }

    @Test(arguments: ["https://example.com/x", " HTTP://EXAMPLE.COM\n"])
    func `copied link text is a link`(text: String) {
        let items = SendItems.clipboard(board { $0.setString(text, forType: .string) })
        #expect(items?.urls.count == 1)
        #expect(items?.texts.isEmpty == true)
    }

    @Test(arguments: ["hello", "https://example.com and more", "ftp://example.com", "  x  "])
    func `other text stays text, as written`(text: String) {
        let items = SendItems.clipboard(board { $0.setString(text, forType: .string) })
        #expect(items == SendItems(texts: [text]))
    }

    @Test func `nothing usable gives nil`() {
        #expect(SendItems.clipboard(board { _ in }) == nil)
        #expect(SendItems.clipboard(board { $0.setString("", forType: .string) }) == nil)
    }

    @Test func `a picture goes when there is no text, PNG first`() {
        let png = Data([1, 2, 3])
        let tiff = Data([4, 5, 6])
        #expect(SendItems.clipboard(board { $0.setData(png, forType: .png) }) == SendItems(image: .png(png)))
        #expect(SendItems.clipboard(board { $0.setData(tiff, forType: .tiff) }) == SendItems(image: .tiff(tiff)))
        let both = board {
            $0.declareTypes([.png, .tiff], owner: nil)
            $0.setData(png, forType: .png)
            $0.setData(tiff, forType: .tiff)
        }
        #expect(SendItems.clipboard(both) == SendItems(image: .png(png)))
        let withText = board {
            $0.declareTypes([.string, .png], owner: nil)
            $0.setString("caption", forType: .string)
            $0.setData(png, forType: .png)
        }
        #expect(SendItems.clipboard(withText) == SendItems(texts: ["caption"]))
    }
}

@Suite struct SummaryTests {
    private let turkey = Locale(identifier: "tr_TR")

    @Test func `one kind says its name`() {
        #expect(ItemKind.summary([.photo, .photo, .photo], locale: turkey) == "3 photos")
        #expect(ItemKind.summary([.link], locale: turkey) == "1 link")
        #expect(ItemKind.summary([.folder, .folder], locale: turkey) == "2 folders")
    }

    @Test func `a mix says items`() {
        #expect(ItemKind.summary([.photo, .text], locale: turkey) == "2 items")
    }

    @Test func `the kind of a path comes from the disk`() throws {
        let scratch = Scratch()
        #expect(ItemKind.of(path: scratch.folder.path) == .folder)
        let photo = scratch.url("a.png")
        try writeImage(to: photo, side: 8)
        #expect(ItemKind.of(path: photo.path) == .photo)
        let note = scratch.url("a.txt")
        try Data("x".utf8).write(to: note)
        #expect(ItemKind.of(path: note.path) == .file)
        #expect(ItemKind.of(path: scratch.url("gone").path) == .file)
    }
}

@Suite struct CoreEventTests {
    @Test func `a request leaves out what it does not hold`() throws {
        var request = SendRequest(host: "a.local.", port: 9, deviceID: "ff")
        request.paths = ["/a"]
        let json = try JSONSerialization.jsonObject(with: JSONEncoder().encode(request))
        let fields = try #require(json as? [String: Any])
        #expect(Set(fields.keys) == ["host", "port", "device_id", "paths"])
    }

    @Test func `the preview goes by its wire name`() throws {
        var request = SendRequest(host: "a", port: 9, deviceID: "ff")
        request.previewJPEG = "/9j/"
        let json = String(decoding: try JSONEncoder().encode(request), as: UTF8.self)
        #expect(json.contains("\"preview_jpeg\""))
    }

    @Test func `progress reads as the core writes it`() {
        // The forms of Event::to_json in crates/osprey-core/src/engine.rs.
        let full = #"{"event":"progress","id":3,"bytes_done":1,"bytes_total":2,"seconds_left":4}"#
        #expect(
            CoreEvent(json: full)
                == .progress(TransferProgress(id: 3, bytesDone: 1, bytesTotal: 2, secondsLeft: 4)))
        let named = #"{"event":"progress","id":3,"bytes_done":0,"bytes_total":2,"current_name":"é"}"#
        #expect(
            CoreEvent(json: named)
                == .progress(TransferProgress(id: 3, bytesDone: 0, bytesTotal: 2, currentName: "é")))
    }

    @Test func `ended reads as the core writes it`() {
        let json = #"""
            {"event":"ended","id":1,"direction":"send","state":"cancelled","reason":"timeout",\#
            "files":[],"texts":[],"urls":[]}
            """#
        #expect(
            CoreEvent(json: json)
                == .ended(
                    TransferEnd(
                        id: 1, direction: "send", state: "cancelled", reason: "timeout", files: [],
                        texts: [], urls: [])))
    }
}

final class FakeCore: SendCore {
    var requests: [SendRequest] = []
    var cancelled: [UInt64] = []
    var answers: [Result<UInt64, CoreDevice.Failure>] = []
    var reachable = true
    var heif = true
    /// Runs in `send`, while the core would be reading the paths.
    var onSend: ((SendRequest) -> Void)?

    func destination(of id: String) -> SendDestination? {
        reachable
            ? SendDestination(host: "\(id).local.", port: 1, deviceID: "full-\(id)", heif: heif)
            : nil
    }

    func send(_ request: SendRequest) -> Result<UInt64, CoreDevice.Failure> {
        requests.append(request)
        onSend?(request)
        return answers.isEmpty ? .success(UInt64(requests.count)) : answers.removeFirst()
    }

    func cancel(_ id: UInt64) {
        cancelled.append(id)
    }
}

@Suite struct SendFlowTests {
    private let device = Device(id: "pc", name: "PC", kind: .desktop, status: .paired)
    private let text = SendItems(texts: ["hi"])

    private func started(_ core: FakeCore, _ items: SendItems? = nil) async -> SendFlow {
        let flow = SendFlow()
        flow.core = core
        flow.start(items ?? text, to: device)
        await settled(flow)
        return flow
    }

    /// Past preparing, which ends on a later turn of main.
    private func settled(_ flow: SendFlow) async {
        for _ in 0..<500 where flow.model?.phase == .preparing {
            try? await Task.sleep(for: .milliseconds(2))
        }
    }

    private func end(_ id: UInt64, _ state: String, _ reason: String? = nil) -> CoreEvent {
        .ended(TransferEnd(id: id, direction: "send", state: state, reason: reason))
    }

    /// A 300 by 200 picture with transparency, in `type`.
    private func picture(_ type: UTType) throws -> Data {
        let context = try #require(
            CGContext(
                data: nil, width: 300, height: 200, bitsPerComponent: 8, bytesPerRow: 0,
                space: CGColorSpace(name: CGColorSpace.sRGB)!,
                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue))
        context.setFillColor(CGColor(srgbRed: 0.9, green: 0.3, blue: 0.1, alpha: 1))
        context.fill(CGRect(x: 0, y: 0, width: 150, height: 200))
        let output = NSMutableData()
        let destination = try #require(
            CGImageDestinationCreateWithData(output, type.identifier as CFString, 1, nil))
        CGImageDestinationAddImage(destination, try #require(context.makeImage()), nil)
        #expect(CGImageDestinationFinalize(destination))
        return output as Data
    }

    @Test(arguments: [UTType.png, .tiff])
    func `a clipboard picture goes as a PNG with a preview`(type: UTType) async throws {
        let core = FakeCore()
        let data = try picture(type)
        let items = SendItems(image: type == .png ? .png(data) : .tiff(data))
        let flow = await started(core, items)
        #expect(flow.model?.phase == .waiting)
        let request = try #require(core.requests.first)
        let png = try #require(request.image.flatMap { Data(base64Encoded: $0) })
        #expect(png.starts(with: [0x89, 0x50, 0x4E, 0x47]))
        if type == .png {
            #expect(png == data, "a PNG goes as it is")
        }
        let source = try #require(CGImageSourceCreateWithData(png as CFData, nil))
        let size = try #require(CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any])
        #expect(size[kCGImagePropertyPixelWidth] as? Int == 300)
        #expect(size[kCGImagePropertyHasAlpha] as? Bool == true)
        #expect(request.previewJPEG != nil)
        #expect(request.paths == nil && request.texts == nil && request.urls == nil)
        flow.handle(end(1, "done"))
        #expect(flow.model?.phase == .sent(summary: ItemKind.summary([.image])))
    }

    @Test func `a picture ImageIO cannot read goes nowhere`() async {
        let core = FakeCore()
        let flow = await started(core, SendItems(image: .tiff(Data([1, 2, 3]))))
        #expect(core.requests.isEmpty)
        #expect(
            flow.model?.phase == .failed(reason: UIString.failedImageTooLarge.text, canRetry: false))
    }

    @Test func `a picture the core refuses is too large to send`() async throws {
        let core = FakeCore()
        core.answers = [.failure(CoreDevice.Failure(code: OSPREY_ERR_ARGUMENT))]
        let flow = await started(core, SendItems(image: .png(try picture(.png))))
        #expect(core.requests.count == 1)
        #expect(
            flow.model?.phase == .failed(reason: UIString.failedImageTooLarge.text, canRetry: false))
    }

    @Test func `a peer that takes no pictures asks for an update`() async throws {
        let core = FakeCore()
        let flow = await started(core, SendItems(image: .png(try picture(.png))))
        flow.handle(end(1, "failed", "no_images"))
        #expect(flow.model?.phase == .failed(reason: UIString.failedNoImages.text, canRetry: true))
    }

    @Test func `a send opens on preparing and then waits`() async {
        let core = FakeCore()
        let flow = SendFlow()
        flow.core = core
        flow.start(text, to: device)
        #expect(flow.model?.phase == .preparing)
        await settled(flow)
        #expect(flow.model?.phase == .waiting)
        #expect(core.requests.first?.deviceID == "full-pc")
        #expect(core.requests.first?.texts == ["hi"])
        #expect(core.requests.first?.paths == nil)
    }

    @Test func `a preview goes in as base64`() async throws {
        let scratch = Scratch()
        let photo = scratch.url("a.png")
        try writeImage(to: photo, side: 32)
        let core = FakeCore()
        _ = await started(core, SendItems(paths: [photo.path]))
        let preview = try #require(core.requests.first?.previewJPEG)
        #expect(Data(base64Encoded: preview)?.prefix(2) == Data([0xff, 0xd8]))
    }

    @Test func `the first progress means accepted`() async {
        let core = FakeCore()
        let flow = await started(core)
        flow.handle(
            .progress(TransferProgress(id: 1, bytesDone: 1, bytesTotal: 4, currentName: "a")))
        guard case .moving(let meter) = flow.model?.phase else {
            Issue.record("not moving")
            return
        }
        #expect(meter.fraction == 0.25)
        #expect(flow.model?.ring == 0.25)
    }

    @Test func `events of another transfer change nothing`() async {
        let core = FakeCore()
        let flow = await started(core)
        flow.handle(.progress(TransferProgress(id: 9, bytesDone: 1, bytesTotal: 4)))
        flow.handle(end(9, "done"))
        #expect(flow.model?.phase == .waiting)
    }

    @Test func `done shows the summary`() async {
        let core = FakeCore()
        let flow = await started(core)
        flow.handle(end(1, "done"))
        #expect(flow.model?.phase == .sent(summary: "1 text"))
        #expect(flow.model?.ring == nil)
        #expect(!flow.isActive)
    }

    @Test func `a decline names the peer and offers no retry`() async {
        let core = FakeCore()
        let flow = await started(core)
        flow.handle(end(1, "declined"))
        guard case .stopped(let message, _) = flow.model?.phase else {
            Issue.record("not stopped")
            return
        }
        #expect(message.contains("PC"))
        flow.retry()
        #expect(core.requests.count == 1)
    }

    @Test func `no answer is its own message`() async {
        let core = FakeCore()
        let flow = await started(core)
        flow.handle(end(1, "timed_out"))
        guard case .stopped = flow.model?.phase else {
            Issue.record("not stopped")
            return
        }
    }

    @Test func `a failure can try again with the same items`() async {
        let core = FakeCore()
        let flow = await started(core)
        flow.handle(end(1, "failed", "connection"))
        #expect(
            flow.model?.phase == .failed(reason: UIString.failedConnection.text, canRetry: true))
        flow.retry()
        await settled(flow)
        #expect(core.requests.count == 2)
        #expect(core.requests[1] == core.requests[0])
        #expect(flow.model?.phase == .waiting)
    }

    @Test func `a stale event after a retry changes nothing`() async {
        let core = FakeCore()
        let flow = await started(core)
        flow.handle(end(1, "failed", "connection"))
        flow.retry()
        await settled(flow)
        flow.handle(end(1, "done"))
        #expect(flow.model?.phase == .waiting)
    }

    @Test func `every reason of the header has its own text`() {
        let codes = [
            "connection", "tls", "protocol", "not_accepting", "insufficient_storage",
            "not_allowed", "invalid_ask", "busy", "ask_too_large", "send", "receive", "store",
            "ack_failed",
        ]
        let texts = Set(codes.map(SendFlow.reasonText))
        #expect(texts.count == codes.count)
        #expect(!texts.contains(UIString.failedInternal.text))
        #expect(SendFlow.reasonText("internal") == UIString.failedInternal.text)
        #expect(SendFlow.reasonText("no such code") == UIString.failedInternal.text)
        #expect(SendFlow.reasonText(nil) == UIString.failedInternal.text)
    }

    @Test func `Cancel while preparing never reaches the core`() async throws {
        let core = FakeCore()
        let flow = SendFlow()
        flow.core = core
        flow.start(text, to: device)
        flow.cancel()
        #expect(flow.model == nil)
        try await Task.sleep(for: .milliseconds(100))
        #expect(core.requests.isEmpty)
        #expect(flow.model == nil)
    }

    @Test func `Cancel waits for the ending and leaves nothing on show`() async {
        let core = FakeCore()
        let flow = await started(core)
        flow.cancel()
        #expect(core.cancelled == [1])
        #expect(flow.isActive)
        flow.handle(end(1, "cancelled", "user"))
        #expect(flow.model == nil)
    }

    @Test func `the peer cancelling is said`() async {
        let core = FakeCore()
        let flow = await started(core)
        flow.handle(end(1, "cancelled", "user"))
        guard case .stopped(let message, _) = flow.model?.phase else {
            Issue.record("not stopped")
            return
        }
        #expect(message == UIString.endedCancelled.text)
    }

    @Test func `done still wins after a late Cancel`() async {
        let core = FakeCore()
        let flow = await started(core)
        flow.cancel()
        flow.handle(end(1, "done"))
        #expect(flow.model?.phase == .sent(summary: "1 text"))
    }

    @Test func `a version ending says to update`() async {
        let core = FakeCore()
        let flow = await started(core)
        flow.handle(end(1, "cancelled", "version"))
        #expect(flow.model?.phase == .failed(reason: UIString.failedVersion.text, canRetry: false))
    }

    @Test func `a link the core refuses goes as text`() async {
        let core = FakeCore()
        core.answers = [.failure(CoreDevice.Failure(code: OSPREY_ERR_ARGUMENT)), .success(5)]
        let flow = await started(core, SendItems(urls: ["http://"]))
        #expect(core.requests.count == 2)
        #expect(core.requests[1].urls == nil)
        #expect(core.requests[1].texts == ["http://"])
        #expect(flow.model?.phase == .waiting)
        flow.handle(end(5, "done"))
        #expect(flow.model?.phase == .sent(summary: "1 link"))
    }

    @Test func `a text over the limit cannot try again`() async {
        let core = FakeCore()
        core.answers = [.failure(CoreDevice.Failure(code: OSPREY_ERR_TEXT_TOO_LARGE))]
        let flow = await started(core)
        #expect(
            flow.model?.phase == .failed(reason: UIString.failedTextTooLarge.text, canRetry: false))
    }

    @Test func `a device that left shows as a lost connection`() async {
        let core = FakeCore()
        core.reachable = false
        let flow = await started(core)
        #expect(core.requests.isEmpty)
        #expect(
            flow.model?.phase == .failed(reason: UIString.failedConnection.text, canRetry: true))
    }

    @Test func `a second send waits for the first`() async {
        let core = FakeCore()
        let flow = await started(core)
        flow.start(SendItems(texts: ["other"]), to: device)
        await settled(flow)
        #expect(core.requests.count == 1)
    }
}

/// `SendCoordinator.route` asks `straightOut` for every source: a drop on the icon and the
/// Finder's menu come as `.statusItem`, and a drop in the panel, Choose File and Send Clipboard
/// as `.panel`.
@Suite struct RoutingTests {
    private let paired = Device(id: "p", name: "Office PC", kind: .desktop, status: .paired)
    private let other = Device(id: "q", name: "Laptop", kind: .laptop, status: .paired)
    /// Takes the paired device's name, as anyone in visible mode can.
    private let stranger = Device(id: "s", name: "Office PC", kind: .desktop, status: .visible)
    private let sources: [SendCoordinator.Source] = [.panel, .statusItem]

    @Test func `a lone stranger waits for a click, from anywhere`() {
        for source in sources {
            #expect(
                SendCoordinator.straightOut(devices: [stranger], selection: nil, from: source)
                    == nil)
        }
    }

    @Test func `an old click on a now lone stranger counts for nothing`() {
        for source in sources {
            #expect(
                SendCoordinator.straightOut(devices: [stranger], selection: "s", from: source)
                    == nil)
        }
    }

    @Test func `a lone paired device takes it, from anywhere`() {
        for source in sources {
            #expect(
                SendCoordinator.straightOut(devices: [paired], selection: nil, from: source)
                    == paired)
            #expect(
                SendCoordinator.straightOut(devices: [paired], selection: "x", from: source)
                    == paired)
        }
    }

    @Test func `with several, only the panel follows the clicked row`() {
        let devices = [paired, other, stranger]
        #expect(
            SendCoordinator.straightOut(devices: devices, selection: "q", from: .panel) == other)
        #expect(
            SendCoordinator.straightOut(devices: devices, selection: "s", from: .panel)
                == stranger)
        #expect(
            SendCoordinator.straightOut(devices: devices, selection: "q", from: .statusItem)
                == nil)
    }

    @Test func `with several and no click, everything waits`() {
        for source in sources {
            #expect(
                SendCoordinator.straightOut(devices: [paired, other], selection: nil, from: source)
                    == nil)
            #expect(
                SendCoordinator.straightOut(devices: [paired, other], selection: "gone", from: source)
                    == nil)
        }
    }

    @Test func `no device, nothing goes`() {
        for source in sources {
            #expect(SendCoordinator.straightOut(devices: [], selection: "p", from: source) == nil)
        }
    }
}

@Suite struct SendMeterTests {
    private let turkey = Locale(identifier: "tr_TR")

    @Test func `the count is in bytes, in the user's format`() {
        let meter = SendMeter(bytesDone: 12_300_000, bytesTotal: 24_600_000)
        #expect(meter.count(locale: turkey) == "12,3 MB / 24,6 MB")
    }

    @Test func `an empty transfer is not a division by zero`() {
        #expect(SendMeter(bytesDone: 0, bytesTotal: 0).fraction == 0)
    }

    @Test func `the fraction stays in range`() {
        #expect(SendMeter(bytesDone: 9, bytesTotal: 4).fraction == 1)
    }

    @Test func `time left under a minute is seconds, and past it rounded up minutes`() {
        func left(_ seconds: UInt64?) -> String? {
            SendMeter(bytesDone: 0, bytesTotal: 1, secondsLeft: seconds).timeLeft(locale: turkey)
        }
        #expect(left(nil) == nil)
        #expect(left(59) == "59 sec left")
        #expect(left(60) == "1 min left")
        #expect(left(61) == "2 min left")
        #expect(left(UInt64.max) != nil)
    }
}

/// A drag that holds only a pasteboard, for the calls AppKit makes at the end of a real drag.
private final class FakeDrag: NSObject, NSDraggingInfo {
    let draggingPasteboard: NSPasteboard

    init(paths: [String]) {
        draggingPasteboard = NSPasteboard.withUniqueName()
        draggingPasteboard.clearContents()
        draggingPasteboard.writeObjects(paths.map { URL(fileURLWithPath: $0) as NSURL })
    }

    var draggingDestinationWindow: NSWindow? { nil }
    var draggingSourceOperationMask: NSDragOperation { .copy }
    var draggingLocation: NSPoint { .zero }
    var draggedImageLocation: NSPoint { .zero }
    var draggedImage: NSImage? { nil }
    var draggingSource: Any? { nil }
    var draggingSequenceNumber: Int { 0 }
    var draggingFormation: NSDraggingFormation = .default
    var animatesToDestination = false
    var numberOfValidItemsForDrop = 0
    var springLoadingHighlight: NSSpringLoadingHighlight { .none }
    func slideDraggedImage(to screenPoint: NSPoint) {}
    func enumerateDraggingItems(
        options enumOpts: NSDraggingItemEnumerationOptions,
        for view: NSView?,
        classes classArray: [AnyClass],
        searchOptions: [NSPasteboard.ReadingOptionKey: Any],
        using block: (NSDraggingItem, Int, UnsafeMutablePointer<ObjCBool>) -> Void
    ) {}
    func resetSpringLoading() {}
}

@Suite struct DropTests {
    private func actions(
        canDrop: Bool = true, dropped: @escaping ([String]) -> Void
    ) -> PanelActions {
        PanelActions(
            select: { _ in },
            chooseFile: {},
            sendClipboard: {},
            drop: {
                dropped($0)
                return true
            },
            statusDrop: { _ in false },
            canDrop: { canDrop },
            cancel: {},
            retry: {},
            dismiss: {},
            accept: { _ in },
            decline: { _ in },
            openFolder: {},
            openLink: {})
    }

    @Test func `the panel takes dropped files`() {
        var got: [String] = []
        let view = IdleView(model: .sample, actions: actions { got = $0 })
        let drag = FakeDrag(paths: ["/tmp/a", "/tmp/b c"])
        var entered = false
        view.onDragEntered = { entered = true }
        #expect(view.draggingEntered(drag) == .copy)
        #expect(entered)
        #expect(view.registeredDraggedTypes.contains(.fileURL))
        #expect(view.performDragOperation(drag))
        #expect(got == ["/tmp/a", "/tmp/b c"])
    }

    @Test func `a running transfer refuses the drag`() {
        let view = IdleView(model: .sample, actions: actions(canDrop: false) { _ in })
        #expect(view.draggingEntered(FakeDrag(paths: ["/tmp/a"])) == [])
    }

    @Test func `a drag with no file is refused`() {
        let view = IdleView(model: .sample, actions: actions { _ in })
        #expect(view.draggingEntered(FakeDrag(paths: [])) == [])
    }

    @Test func `a drawn panel takes no drag`() {
        #expect(IdleView(model: .sample).registeredDraggedTypes.isEmpty)
    }

    @Test func `the status item takes dropped files`() {
        var got: [String] = []
        var hover: [Bool] = []
        let target = StatusDropTarget()
        target.canDrop = { true }
        target.onDrop = {
            got = $0
            return true
        }
        target.onHover = { hover.append($0) }
        let drag = FakeDrag(paths: ["/tmp/a"])
        #expect(target.draggingEntered(drag) == .copy)
        target.draggingExited(drag)
        #expect(target.draggingEntered(drag) == .copy)
        #expect(target.performDragOperation(drag))
        #expect(got == ["/tmp/a"])
        #expect(hover == [true, false, true, false])
    }

    @Test func `the status item refuses during a transfer`() {
        let target = StatusDropTarget()
        target.canDrop = { false }
        #expect(target.draggingEntered(FakeDrag(paths: ["/tmp/a"])) == [])
    }
}

@Suite struct TransferViewTests {
    private func buttons(_ view: NSView) -> [ActionButton] {
        view.subviews.compactMap { $0 as? ActionButton }
    }

    @Test func `waiting has the sketch's height and one button`() {
        let view = TransferView(model: .sample(.waiting))
        #expect(view.frame.size == NSSize(width: 340, height: 106))
        #expect(buttons(view).map { $0.frame.width } == [312])
    }

    @Test func `a transfer adds the bar and its line`() {
        let view = TransferView(model: .sample(.moving(.sample)))
        #expect(view.frame.height == 145)
        #expect(view.subviews.contains { $0 is ProgressBar })
    }

    @Test func `a failure offers Try Again only when it can help`() {
        let retry = TransferView(model: .sample(.failed(reason: "x", canRetry: true)))
        #expect(buttons(retry).count == 2)
        let final = TransferView(model: .sample(.failed(reason: "x", canRetry: false)))
        #expect(buttons(final).count == 1)
    }

    @Test func `every result sits on whole points`() {
        let phases: [SendPhase] = [
            .preparing, .converting(done: 1, total: 3), .waiting, .moving(.sample),
            .sent(summary: "1 file"),
            .stopped(message: "m", summary: "s"), .failed(reason: "r", canRetry: true),
        ]
        for phase in phases {
            let view = TransferView(model: .sample(phase))
            #expect(view.frame.height == view.frame.height.rounded())
            for child in view.subviews {
                #expect(child.frame.minY == child.frame.minY.rounded(), "\(child)")
            }
        }
    }

    @Test func `the longest reasons grow the view instead of being cut`() {
        let lines = "Diğer cihaz yalnızca eşleşmiş cihazları kabul ediyor, Diğer cihaz"
        let short = TransferView(model: .sample(.failed(reason: "x", canRetry: true)))
        let long = TransferView(model: .sample(.failed(reason: lines, canRetry: true)))
        #expect(long.frame.height > short.frame.height)
    }

    @Test func `progress goes into the view on show, so Cancel survives`() {
        let view = TransferView(model: .sample(.moving(.sample)))
        var next = SendMeter.sample
        next.bytesDone += 1
        #expect(view.takes(.sample(.moving(next))))
        #expect(!view.takes(.sample(.sent(summary: "x"))))
        let waiting = TransferView(model: .sample(.waiting))
        #expect(!waiting.takes(.sample(.moving(next))))
    }

    @Test func `progress in place renames the file for VoiceOver too`() {
        var first = SendMeter.sample
        first.file = PeerText("0000.bin")
        let view = TransferView(model: .sample(.moving(first)))
        let bar = view.subviews.compactMap { $0 as? ProgressBar }.first
        var next = first
        next.bytesDone += 1
        next.file = PeerText("0412.bin")
        view.model = .sample(.moving(next))
        let line = UIString.transferSendingFile(file: PeerText("0412.bin").text)
        #expect(view.accessibilityLabel() == TransferView.accessibilityText(.sample(.moving(next))))
        #expect(view.accessibilityLabel()?.contains(line) == true)
        #expect(bar?.accessibilityLabel() == line)
    }

    @Test func `a press reaches the action`() {
        var pressed = 0
        let button = ActionButton(frame: NSRect(x: 0, y: 0, width: 80, height: 30), title: "Go")
        button.onPress = { pressed += 1 }
        #expect(button.accessibilityPerformPress())
        #expect(pressed == 1)
    }

    @Test func `Reduce Motion keeps a pressed control at its size`() {
        let button = ActionButton(frame: NSRect(x: 0, y: 0, width: 80, height: 30), title: "Go")
        button.isPressed = true
        let system = PanelControl.reduceMotion
        defer { PanelControl.reduceMotion = system }
        PanelControl.reduceMotion = { false }
        #expect(button.scalesOnPress)
        PanelControl.reduceMotion = { true }
        #expect(!button.scalesOnPress)
    }

    @Test func `an inert control refuses a press`() {
        let row = DeviceRow(
            frame: NSRect(x: 0, y: 0, width: 80, height: 54),
            icon: .plus, name: "n", detail: "d", mark: nil)
        #expect(!row.accessibilityPerformPress())
    }

    @Test func `the ring fills as it should`() throws {
        func dark(_ fraction: Double) throws -> Int {
            let image = Icon.ringImage(fraction: fraction)
            let tiff = try #require(image.tiffRepresentation)
            let rep = try #require(NSBitmapImageRep(data: tiff))
            var count = 0
            for x in 0..<rep.pixelsWide {
                for y in 0..<rep.pixelsHigh where (rep.colorAt(x: x, y: y)?.alphaComponent ?? 0) > 0.6 {
                    count += 1
                }
            }
            return count
        }
        #expect(try dark(0.5) > dark(0))
        #expect(try dark(1) > dark(0.5))
    }

    @Test func `the file picker takes files and folders, several at once`() {
        let panel = FilePicker.makePanel()
        #expect(panel.canChooseFiles)
        #expect(panel.canChooseDirectories)
        #expect(panel.allowsMultipleSelection)
    }

    @Test func `the keyboard goes back only to another app that still runs`() {
        #expect(FilePicker.returnsTo(42, terminated: false, own: 7))
        #expect(!FilePicker.returnsTo(42, terminated: true, own: 7))
        #expect(!FilePicker.returnsTo(7, terminated: false, own: 7))
    }

    @Test func `a hand-back goes on once, whichever trigger comes first`() {
        var runs = 0
        let once = FilePicker.Once { runs += 1 }
        once.run()
        once.run()
        #expect(runs == 1)
    }
}
