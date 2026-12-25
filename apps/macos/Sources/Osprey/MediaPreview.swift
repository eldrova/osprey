import AVFoundation
import Foundation
import ImageIO
import UniformTypeIdentifiers

/// The JPEG thumbnail of an Ask. Everything here works on files and may be slow, so none of it
/// runs on the main thread.
nonisolated enum MediaPreview {
    enum Kind {
        case image
        case video
    }

    /// `preview_jpeg` in docs/protocol.md: a larger one fails the whole send.
    static let largest = 65_536
    /// A slow file must not hold up the send, which goes without a preview after this.
    static let limit: TimeInterval = 2
    /// From large to small. The first that fits wins, and a photo fits at the first size.
    private static let sides: [CGFloat] = [320, 240, 160, 96, 48]
    private static let qualities = [0.7, 0.5, 0.3]
    /// This app sends 320 at most, so anything far over that is no thumbnail.
    private static let largestIncomingSide = 1024
    /// Twice the 48-point tile, with room to crop a wide image to a square.
    private static let incomingSide = 192

    /// The `preview_jpeg` of an Ask, ready to draw, or nil when it is not a plain JPEG. A peer
    /// sent these bytes and can declare any size in them, so the size is read before the pixels,
    /// and what comes back is small. Safe on the main thread: both limits bound the work.
    static func image(fromBase64 text: String) -> CGImage? {
        guard let data = Data(base64Encoded: text), data.count <= largest else { return nil }
        let hint = [kCGImageSourceTypeIdentifierHint: UTType.jpeg.identifier] as CFDictionary
        guard
            let source = CGImageSourceCreateWithData(data as CFData, hint),
            CGImageSourceGetType(source) as String? == UTType.jpeg.identifier,
            let size = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
            let width = size[kCGImagePropertyPixelWidth] as? Int,
            let height = size[kCGImagePropertyPixelHeight] as? Int,
            max(width, height) <= largestIncomingSide
        else { return nil }
        let options: [CFString: Any] = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: incomingSide,
            kCGImageSourceShouldCache: false,
        ]
        return CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary)
    }

    static func kind(of type: UTType?) -> Kind? {
        guard let type else { return nil }
        if type.conforms(to: .image) {
            return .image
        }
        return type.conforms(to: .movie) ? .video : nil
    }

    /// A thumbnail of the first image or video among `paths`, or nil. A preview that cannot be
    /// made is no reason to stop the send.
    static func first(of paths: [String]) async -> Data? {
        for path in paths {
            let url = URL(fileURLWithPath: path)
            let type = (try? url.resourceValues(forKeys: [.contentTypeKey]))?.contentType
            guard let kind = kind(of: type) else { continue }
            return await limited { await make(url, kind: kind) }
        }
        return nil
    }

    static func make(_ url: URL, kind: Kind) async -> Data? {
        for side in sides {
            let image: CGImage?
            switch kind {
            case .image: image = thumbnail(of: url, side: side)
            case .video: image = await frame(of: url, side: side)
            }
            guard let image else { return nil }
            for quality in qualities {
                if let jpeg = encode(image, quality: quality), jpeg.count <= largest {
                    return jpeg
                }
            }
        }
        return nil
    }

    static func thumbnail(of url: URL, side: CGFloat) -> CGImage? {
        CGImageSourceCreateWithURL(url as CFURL, nil).flatMap { thumbnail(of: $0, side: side) }
    }

    static func thumbnail(of source: CGImageSource, side: CGFloat) -> CGImage? {
        CGImageSourceCreateThumbnailAtIndex(
            source,
            0,
            [
                kCGImageSourceCreateThumbnailFromImageAlways: true,
                kCGImageSourceCreateThumbnailWithTransform: true,
                kCGImageSourceThumbnailMaxPixelSize: side,
                kCGImageSourceShouldCache: false,
            ] as CFDictionary)
    }

    /// What a clipboard picture sends: the PNG for the core and the Ask's preview. A PNG goes as
    /// it is; a TIFF goes as a PNG of its first image's pixels. Nil when ImageIO reads no image.
    /// The core checks the PNG's size and header itself. In memory, so no time limit.
    static func picture(_ image: ClipboardImage) -> (png: Data, preview: Data?)? {
        let png: Data
        switch image {
        case .png(let data):
            png = data
        case .tiff(let data):
            guard
                let source = CGImageSourceCreateWithData(data as CFData, nil),
                let pixels = CGImageSourceCreateImageAtIndex(source, 0, nil),
                let made = encodePNG(pixels)
            else { return nil }
            png = made
        }
        let hint = [kCGImageSourceTypeIdentifierHint: UTType.png.identifier] as CFDictionary
        guard
            let source = CGImageSourceCreateWithData(png as CFData, hint),
            CGImageSourceGetType(source) as String? == UTType.png.identifier,
            CGImageSourceGetCount(source) > 0
        else { return nil }
        return (png, preview(of: source))
    }

    private static func preview(of source: CGImageSource) -> Data? {
        for side in sides {
            guard let image = thumbnail(of: source, side: side) else { return nil }
            for quality in qualities {
                if let jpeg = encode(image, quality: quality), jpeg.count <= largest {
                    return jpeg
                }
            }
        }
        return nil
    }

    /// Pixels only, as `encode`.
    private static func encodePNG(_ image: CGImage) -> Data? {
        let data = NSMutableData()
        guard
            let destination = CGImageDestinationCreateWithData(
                data, UTType.png.identifier as CFString, 1, nil)
        else { return nil }
        CGImageDestinationAddImage(destination, image, nil)
        return CGImageDestinationFinalize(destination) ? data as Data : nil
    }

    /// One second in, because many videos open on black. A shorter one falls back to its start.
    private static func frame(of url: URL, side: CGFloat) async -> CGImage? {
        let generator = AVAssetImageGenerator(asset: AVURLAsset(url: url))
        generator.appliesPreferredTrackTransform = true
        generator.maximumSize = CGSize(width: side, height: side)
        for time in [CMTime(value: 1, timescale: 1), .zero] {
            if let image = try? await generator.image(at: time).image {
                return image
            }
        }
        return nil
    }

    /// Writes pixels only. No metadata goes in, or a photo's location would reach the receiver
    /// before anyone accepted.
    static func encode(_ image: CGImage, quality: Double) -> Data? {
        let data = NSMutableData()
        guard
            let destination = CGImageDestinationCreateWithData(
                data, UTType.jpeg.identifier as CFString, 1, nil)
        else { return nil }
        CGImageDestinationAddImage(
            destination,
            image,
            [
                kCGImageDestinationLossyCompressionQuality: quality,
                // JPEG has no alpha, and a transparent PNG would otherwise turn black.
                kCGImageDestinationBackgroundColor: CGColor(gray: 1, alpha: 1),
            ] as CFDictionary)
        return CGImageDestinationFinalize(destination) ? data as Data : nil
    }

    /// Gives up waiting after `limit`. The work may run on, because ImageIO cannot be stopped,
    /// and then ends by itself.
    static func limited<Value: Sendable>(
        _ work: @escaping @Sendable () async -> Value?
    ) async -> Value? {
        await withCheckedContinuation { continuation in
            let once = Once(continuation)
            Task.detached(priority: .utility) { once.finish(await work()) }
            DispatchQueue.global().asyncAfter(deadline: .now() + limit) { once.finish(nil) }
        }
    }

    private final class Once<Value: Sendable>: @unchecked Sendable {
        private let lock = NSLock()
        private var continuation: CheckedContinuation<Value?, Never>?

        init(_ continuation: CheckedContinuation<Value?, Never>) {
            self.continuation = continuation
        }

        func finish(_ value: Value?) {
            lock.lock()
            let continuation = continuation
            self.continuation = nil
            lock.unlock()
            continuation?.resume(returning: value)
        }
    }
}
