import AVFoundation
import AppKit
import COsprey
import ImageIO
import Testing
import UniformTypeIdentifiers

@testable import Osprey

/// Red on the left, blue on the right, so a turn shows. With `alpha`, the right half is clear.
private func twoColors(width: Int, height: Int, alpha: Bool = false) throws -> CGImage {
    let context = try #require(
        CGContext(
            data: nil,
            width: width,
            height: height,
            bitsPerComponent: 8,
            bytesPerRow: 0,
            space: CGColorSpace(name: CGColorSpace.sRGB)!,
            // A camera's HEIC has no alpha, and only then does the JPEG copy from the source.
            bitmapInfo: (alpha ? CGImageAlphaInfo.premultipliedLast : .noneSkipLast).rawValue))
    context.setFillColor(CGColor(red: 1, green: 0, blue: 0, alpha: 1))
    context.fill(CGRect(x: 0, y: 0, width: width / 2, height: height))
    if !alpha {
        context.setFillColor(CGColor(red: 0, green: 0, blue: 1, alpha: 1))
        context.fill(CGRect(x: width / 2, y: 0, width: width - width / 2, height: height))
    }
    return try #require(context.makeImage())
}

private let cameraMetadata: [CFString: Any] = [
    kCGImagePropertyOrientation: 6,
    kCGImagePropertyTIFFDictionary: [kCGImagePropertyTIFFOrientation: 6],
    kCGImagePropertyExifDictionary: [kCGImagePropertyExifDateTimeOriginal: "2026:01:02 03:04:05"],
    kCGImagePropertyGPSDictionary: [
        kCGImagePropertyGPSLatitude: 41.0,
        kCGImagePropertyGPSLatitudeRef: "N",
        kCGImagePropertyGPSLongitude: 29.0,
        kCGImagePropertyGPSLongitudeRef: "E",
    ],
]

private func writeHEIC(
    to url: URL,
    contentIdentifier: String? = nil,
    metadata: [CFString: Any] = [:],
    alpha: Bool = false
) throws {
    let destination = try #require(
        CGImageDestinationCreateWithURL(url as CFURL, UTType.heic.identifier as CFString, 1, nil))
    var properties = metadata
    if let contentIdentifier {
        properties[kCGImagePropertyMakerAppleDictionary] = ["17": contentIdentifier]
    }
    CGImageDestinationAddImage(
        destination, try twoColors(width: 64, height: 32, alpha: alpha), properties as CFDictionary)
    #expect(CGImageDestinationFinalize(destination))
}

private func properties(of url: URL) throws -> [CFString: Any] {
    let source = try #require(CGImageSourceCreateWithURL(url as CFURL, nil))
    return try #require(CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any])
}

/// The image as a viewer shows it, with its orientation applied.
private func shown(_ url: URL) throws -> NSBitmapImageRep {
    let source = try #require(CGImageSourceCreateWithURL(url as CFURL, nil))
    let image = try #require(
        CGImageSourceCreateThumbnailAtIndex(
            source,
            0,
            [
                kCGImageSourceCreateThumbnailFromImageAlways: true,
                kCGImageSourceCreateThumbnailWithTransform: true,
            ] as CFDictionary))
    return NSBitmapImageRep(cgImage: image)
}

private func prepared(
    _ paths: [URL], heif: Bool = false, root: URL
) async -> PreparedMedia {
    await MediaConversion.prepare(
        paths.map(\.path), receiverReadsHEIF: heif, root: root
    ) { _, _ in }
}

@Suite struct HEIFCheckTests {
    @Test func `this Mac says it reads HEIF`() {
        #expect(MediaConversion.canReadHEIF)
    }

    @Test func `the look-up's answer reaches a send`() {
        let info = { heif in
            DeviceInfo(
                deviceID: "ab", name: "PC", model: "M", os: "windows", trust: "paired",
                heif: heif, accepting: true)
        }
        let target = ServiceResolver.Target(host: "pc.local.", port: 7)
        #expect(SendDestination(target: target, info: info(true)).heif)
        #expect(!SendDestination(target: target, info: info(false)).heif)
    }

    @Test func `which files count as stills`() throws {
        let scratch = Scratch()
        for name in ["a.heic", "b.HEIC", "c.heif", "d.HEIF", "e.hif"] {
            let url = scratch.url(name)
            try Data("x".utf8).write(to: url)
            #expect(MediaConversion.isStill(url.path), "\(name)")
        }
        for name in ["f.jpg", "g.heics", "h.png", "i.mov", "j.txt"] {
            let url = scratch.url(name)
            try Data("x".utf8).write(to: url)
            #expect(!MediaConversion.isStill(url.path), "\(name)")
        }
        let folder = scratch.url("folder.heic")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        #expect(!MediaConversion.isStill(folder.path))
        let link = scratch.url("link.heic")
        try FileManager.default.createSymbolicLink(
            at: link, withDestinationURL: scratch.url("a.heic"))
        #expect(!MediaConversion.isStill(link.path))
        #expect(!MediaConversion.isStill(scratch.url("gone.heic").path))
    }
}

@Suite struct MediaConversionTests {
    @Test func `a HEIC becomes a JPEG and keeps orientation, date and GPS`() async throws {
        let scratch = Scratch()
        let original = scratch.url("IMG_0001.HEIC")
        try writeHEIC(to: original, metadata: cameraMetadata)
        let media = await prepared([original], root: scratch.url("temp"))

        let path = try #require(media.paths.first)
        let copy = URL(fileURLWithPath: path)
        #expect(copy.lastPathComponent == "IMG_0001.jpg")
        let source = try #require(CGImageSourceCreateWithURL(copy as CFURL, nil))
        #expect(CGImageSourceGetType(source) as String? == UTType.jpeg.identifier)

        let kept = try properties(of: copy)
        #expect(kept[kCGImagePropertyOrientation] as? Int == 6)
        // The tag stays and the pixels stay, or a viewer would turn them twice.
        #expect(kept[kCGImagePropertyPixelWidth] as? Int == 64)
        #expect(kept[kCGImagePropertyPixelHeight] as? Int == 32)
        let exif = kept[kCGImagePropertyExifDictionary] as? [CFString: Any]
        #expect(exif?[kCGImagePropertyExifDateTimeOriginal] as? String == "2026:01:02 03:04:05")
        let gps = kept[kCGImagePropertyGPSDictionary] as? [CFString: Any]
        #expect(gps?[kCGImagePropertyGPSLatitude] as? Double == 41)
        #expect(gps?[kCGImagePropertyGPSLatitudeRef] as? String == "N")
        #expect(gps?[kCGImagePropertyGPSLongitude] as? Double == 29)
        #expect(gps?[kCGImagePropertyGPSLongitudeRef] as? String == "E")
        media.discard()
    }

    @Test func `the copy shows the same way up as the original`() async throws {
        let scratch = Scratch()
        let original = scratch.url("turned.heic")
        try writeHEIC(to: original, metadata: cameraMetadata)
        let media = await prepared([original], root: scratch.url("temp"))
        let before = try shown(original)
        let after = try shown(URL(fileURLWithPath: try #require(media.paths.first)))
        #expect(before.pixelsWide == 32)
        #expect(before.pixelsHigh == 64)
        #expect(after.pixelsWide == 32)
        #expect(after.pixelsHigh == 64)
        for y in [8, 56] {
            let wanted = try #require(before.colorAt(x: 16, y: y)?.usingColorSpace(.sRGB))
            let got = try #require(after.colorAt(x: 16, y: y)?.usingColorSpace(.sRGB))
            #expect(abs(wanted.redComponent - got.redComponent) < 0.1, "at \(y)")
            #expect(abs(wanted.blueComponent - got.blueComponent) < 0.1, "at \(y)")
        }
    }

    @Test func `of several images the primary one goes`() async throws {
        let scratch = Scratch()
        let original = scratch.url("two.heic")
        let destination = try #require(
            CGImageDestinationCreateWithURL(
                original as CFURL, UTType.heic.identifier as CFString, 2, nil))
        CGImageDestinationAddImage(destination, try twoColors(width: 32, height: 32), nil)
        CGImageDestinationAddImage(
            destination, try twoColors(width: 64, height: 16),
            [kCGImagePropertyPrimaryImage: true] as CFDictionary)
        #expect(CGImageDestinationFinalize(destination))
        let source = try #require(CGImageSourceCreateWithURL(original as CFURL, nil))
        #expect(CGImageSourceGetPrimaryImageIndex(source) == 1, "the test file must have this")

        let media = await prepared([original], root: scratch.url("temp"))
        let path = try #require(media.paths.first)
        let kept = try properties(of: URL(fileURLWithPath: path))
        #expect(kept[kCGImagePropertyPixelWidth] as? Int == 64)
    }

    @Test func `the file dates follow the original`() async throws {
        let scratch = Scratch()
        let original = scratch.url("old.heic")
        try writeHEIC(to: original)
        let date = Date(timeIntervalSince1970: 1_600_000_000)
        try FileManager.default.setAttributes(
            [.modificationDate: date, .creationDate: date], ofItemAtPath: original.path)
        let media = await prepared([original], root: scratch.url("temp"))
        let copy = try FileManager.default.attributesOfItem(
            atPath: try #require(media.paths.first))
        #expect(copy[.modificationDate] as? Date == date)
        #expect(copy[.creationDate] as? Date == date)
    }

    @Test func `transparency turns white, not black`() async throws {
        let scratch = Scratch()
        let original = scratch.url("clear.heic")
        try writeHEIC(to: original, metadata: cameraMetadata, alpha: true)
        let media = await prepared([original], root: scratch.url("temp"))
        let path = try #require(media.paths.first)
        let image = try shown(URL(fileURLWithPath: path))
        // Orientation 6 turns the clear right half to the bottom.
        let color = try #require(image.colorAt(x: 16, y: 56)?.usingColorSpace(.sRGB))
        #expect(color.greenComponent > 0.9)
        // This path draws the pixels, so check that the metadata came along here too.
        let kept = try properties(of: URL(fileURLWithPath: path))
        #expect(kept[kCGImagePropertyOrientation] as? Int == 6)
        #expect(kept[kCGImagePropertyGPSDictionary] != nil)
        #expect(kept[kCGImagePropertyExifDictionary] != nil)
    }

    @Test func `the original stays exactly as it was`() async throws {
        let scratch = Scratch()
        let original = scratch.url("keep.heic")
        let video = scratch.url("keep.mov")
        let id = UUID().uuidString
        try writeHEIC(to: original, contentIdentifier: id, metadata: cameraMetadata)
        try await writeVideo(to: video, contentIdentifier: id)
        let files = FileManager.default
        func state(_ url: URL) throws -> (Data, Date?) {
            (try Data(contentsOf: url), try files.attributesOfItem(atPath: url.path)[.modificationDate] as? Date)
        }
        let (photoBytes, photoDate) = try state(original)
        let (videoBytes, videoDate) = try state(video)

        let media = await prepared([original, video], root: scratch.url("temp"))
        media.discard()

        let (photoAfter, photoDateAfter) = try state(original)
        let (videoAfter, videoDateAfter) = try state(video)
        #expect(photoAfter == photoBytes)
        #expect(photoDateAfter == photoDate)
        #expect(videoAfter == videoBytes)
        #expect(videoDateAfter == videoDate)
        let folder = try #require(media.folder)
        #expect(!files.fileExists(atPath: folder.path))
    }

    @Test func `a Live Photo sends its still and leaves out the video`() async throws {
        let scratch = Scratch()
        let still = scratch.url("IMG_0002.HEIC")
        let video = scratch.url("IMG_0002.MOV")
        let note = scratch.url("note.txt")
        try Data("x".utf8).write(to: note)
        let id = UUID().uuidString
        try writeHEIC(to: still, contentIdentifier: id)
        try await writeVideo(to: video, contentIdentifier: id)
        #expect(MediaConversion.identifier(ofStill: still) == id)
        #expect(await MediaConversion.identifier(ofMovie: video) == id)

        let media = await prepared([note, still, video], root: scratch.url("temp"))
        #expect(media.paths.count == 2)
        #expect(media.paths.first == note.path)
        #expect(media.paths.last?.hasSuffix("/IMG_0002.jpg") == true)
    }

    @Test func `only a matching identifier leaves a video out`() async throws {
        let scratch = Scratch()
        let still = scratch.url("a.heic")
        let other = scratch.url("other.mov")
        let plain = scratch.url("plain.mov")
        try writeHEIC(to: still, contentIdentifier: UUID().uuidString)
        try await writeVideo(to: other, contentIdentifier: UUID().uuidString)
        try await writeVideo(to: plain)
        let media = await prepared([other, still, plain], root: scratch.url("temp"))
        #expect(media.paths.count == 3)
        #expect(media.paths[0] == other.path)
        #expect(media.paths[1] != still.path)
        #expect(media.paths[2] == plain.path)
    }

    @Test func `a video beside a photo with no identifier stays`() async throws {
        let scratch = Scratch()
        let still = scratch.url("a.heic")
        let video = scratch.url("a.mov")
        try writeHEIC(to: still)
        try await writeVideo(to: video, contentIdentifier: UUID().uuidString)
        let media = await prepared([still, video], root: scratch.url("temp"))
        #expect(media.paths.count == 2)
        #expect(media.paths.last == video.path)
    }

    @Test func `a video alone is never touched`() async throws {
        let scratch = Scratch()
        let video = scratch.url("a.mov")
        try await writeVideo(to: video, contentIdentifier: UUID().uuidString)
        let root = scratch.url("temp")
        let media = await prepared([video], root: root)
        #expect(media == PreparedMedia(paths: [video.path]))
        #expect(!FileManager.default.fileExists(atPath: root.path))
    }

    @Test func `a receiver with HEIF gets everything unchanged`() async throws {
        let scratch = Scratch()
        let still = scratch.url("a.heic")
        let video = scratch.url("a.mov")
        let id = UUID().uuidString
        try writeHEIC(to: still, contentIdentifier: id)
        try await writeVideo(to: video, contentIdentifier: id)
        let root = scratch.url("temp")
        let box = StepBox()
        let media = await MediaConversion.prepare(
            [still.path, video.path], receiverReadsHEIF: true, root: root
        ) { done, total in box.steps.append([done, total]) }
        #expect(media == PreparedMedia(paths: [still.path, video.path]))
        #expect(box.steps.isEmpty)
        #expect(!FileManager.default.fileExists(atPath: root.path))
    }

    @Test func `a photo that cannot convert goes as it is, and the rest still convert`()
        async throws
    {
        let scratch = Scratch()
        let broken = scratch.url("broken.heic")
        try Data("not an image".utf8).write(to: broken)
        let good = scratch.url("good.heic")
        try writeHEIC(to: good)
        let media = await prepared([broken, good], root: scratch.url("temp"))
        #expect(media.paths.first == broken.path)
        #expect(media.paths.last?.hasSuffix("/good.jpg") == true)
    }

    @Test func `with nothing converted no folder is left`() async throws {
        let scratch = Scratch()
        let broken = scratch.url("broken.heic")
        try Data("not an image".utf8).write(to: broken)
        let root = scratch.url("temp")
        let media = await prepared([broken], root: root)
        #expect(media == PreparedMedia(paths: [broken.path]))
        #expect((try? FileManager.default.contentsOfDirectory(atPath: root.path))?.isEmpty ?? true)
    }

    @Test func `two photos of one name stay two files`() async throws {
        let scratch = Scratch()
        let files = FileManager.default
        var originals: [URL] = []
        for folder in ["a", "b"] {
            let url = scratch.url(folder)
            try files.createDirectory(at: url, withIntermediateDirectories: true)
            originals.append(url.appending(path: "IMG.heic"))
            try writeHEIC(to: originals[originals.count - 1])
        }
        let media = await prepared(originals, root: scratch.url("temp"))
        #expect(Set(media.paths).count == 2)
        #expect(media.paths.allSatisfy { $0.hasSuffix("/IMG.jpg") && files.fileExists(atPath: $0) })
    }

    @Test func `progress counts the photos`() async throws {
        let scratch = Scratch()
        let photos = [scratch.url("a.heic"), scratch.url("b.heic")]
        for photo in photos {
            try writeHEIC(to: photo)
        }
        let note = scratch.url("note.txt")
        try Data("x".utf8).write(to: note)
        let box = StepBox()
        _ = await MediaConversion.prepare(
            (photos + [note]).map(\.path), receiverReadsHEIF: false, root: scratch.url("temp")
        ) { done, total in box.steps.append([done, total]) }
        #expect(box.steps == [[0, 2], [1, 2], [2, 2]])
    }

    @Test func `a cancelled preparation stops between photos`() async throws {
        let scratch = Scratch()
        let photos = [scratch.url("a.heic"), scratch.url("b.heic")]
        for photo in photos {
            try writeHEIC(to: photo)
        }
        let root = scratch.url("temp")
        let task = Task {
            await prepared(photos, root: root)
        }
        task.cancel()
        let media = await task.value
        #expect(media == PreparedMedia(paths: photos.map(\.path)))
        #expect((try? FileManager.default.contentsOfDirectory(atPath: root.path))?.isEmpty ?? true)
    }

    @Test func `a sweep clears what a crash left`() throws {
        let scratch = Scratch()
        let root = scratch.url("temp")
        let left = root.appending(path: "x/0")
        try FileManager.default.createDirectory(at: left, withIntermediateDirectories: true)
        MediaConversion.sweep(root: root)
        #expect(!FileManager.default.fileExists(atPath: root.path))
        MediaConversion.sweep(root: root)
    }

    @Test func `a camera's photo copies from the source, with no alpha`() throws {
        let scratch = Scratch()
        let original = scratch.url("opaque.heic")
        try writeHEIC(to: original)
        #expect(try properties(of: original)[kCGImagePropertyHasAlpha] as? Bool != true)
    }

    @Test func `nothing is copied into a preview`() async throws {
        let scratch = Scratch()
        let original = scratch.url("gps.heic")
        try writeHEIC(to: original, metadata: cameraMetadata)
        let media = await prepared([original], root: scratch.url("temp"))
        let jpeg = try #require(await MediaPreview.first(of: media.paths))
        let source = try #require(CGImageSourceCreateWithData(jpeg as CFData, nil))
        let held = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any]
        #expect(held?[kCGImagePropertyGPSDictionary] == nil)
    }
}

private final class StepBox: @unchecked Sendable {
    var steps: [[Int]] = []
    var cancel: (() -> Void)?
}

@Suite struct FolderConversionTests {
    /// Every entry of a folder with its bytes and date, to compare before and after.
    private func snapshot(_ folder: URL) throws -> [String: String] {
        let files = FileManager.default
        var found: [String: String] = [:]
        for relative in try files.subpathsOfDirectory(atPath: folder.path) {
            let url = folder.appending(path: relative)
            let date = try files.attributesOfItem(atPath: url.path)[.modificationDate] as? Date
            let bytes = (try? Data(contentsOf: url))?.hashValue ?? 0
            found[relative] = "\(bytes) \(date?.timeIntervalSince1970 ?? 0)"
        }
        return found
    }

    private func album(_ scratch: Scratch) throws -> URL {
        let album = scratch.url("Album")
        try FileManager.default.createDirectory(
            at: album.appending(path: "Trip/Day 1"), withIntermediateDirectories: true)
        try writeHEIC(to: album.appending(path: "a.HEIC"), metadata: cameraMetadata)
        try writeHEIC(to: album.appending(path: "Trip/Day 1/b.heic"))
        try Data("note".utf8).write(to: album.appending(path: "Trip/note.txt"))
        return album
    }

    @Test func `photos convert at any depth, in a clone of the folder`() async throws {
        let scratch = Scratch()
        let album = try album(scratch)
        let media = await prepared([album], root: scratch.url("temp"))
        let path = try #require(media.paths.first)
        #expect(path != album.path)
        #expect(path.hasSuffix("/Album"))
        let clone = URL(fileURLWithPath: path)
        #expect(
            try FileManager.default.subpathsOfDirectory(atPath: path).sorted() == [
                "Trip", "Trip/Day 1", "Trip/Day 1/b.jpg", "Trip/note.txt", "a.jpg",
            ])
        let kept = try properties(of: clone.appending(path: "a.jpg"))
        #expect(kept[kCGImagePropertyOrientation] as? Int == 6)
        #expect(kept[kCGImagePropertyGPSDictionary] != nil)
    }

    @Test func `the chosen folder stays exactly as it was`() async throws {
        let scratch = Scratch()
        let album = try album(scratch)
        let before = try snapshot(album)
        #expect(before.count == 5)
        let media = await prepared([album], root: scratch.url("temp"))
        #expect(media.folder != nil)
        #expect(try snapshot(album) == before)
        media.discard()
        #expect(try snapshot(album) == before)
    }

    @Test func `a file the conversion leaves alone keeps its date`() async throws {
        let scratch = Scratch()
        let album = try album(scratch)
        let date = Date(timeIntervalSince1970: 1_600_000_000)
        let note = album.appending(path: "Trip/note.txt")
        try FileManager.default.setAttributes([.modificationDate: date], ofItemAtPath: note.path)
        let photo = album.appending(path: "a.HEIC")
        try FileManager.default.setAttributes([.modificationDate: date], ofItemAtPath: photo.path)
        let media = await prepared([album], root: scratch.url("temp"))
        let clone = URL(fileURLWithPath: try #require(media.paths.first))
        for name in ["Trip/note.txt", "a.jpg"] {
            let attributes = try FileManager.default.attributesOfItem(
                atPath: clone.appending(path: name).path)
            #expect(attributes[.modificationDate] as? Date == date, "\(name)")
        }
    }

    @Test func `a Live Photo in a folder loses its video in the clone only`() async throws {
        let scratch = Scratch()
        let album = scratch.url("Album")
        try FileManager.default.createDirectory(at: album, withIntermediateDirectories: true)
        let id = UUID().uuidString
        try writeHEIC(to: album.appending(path: "live.HEIC"), contentIdentifier: id)
        try await writeVideo(to: album.appending(path: "live.MOV"), contentIdentifier: id)
        try writeHEIC(to: album.appending(path: "other.heic"), contentIdentifier: id)
        try await writeVideo(
            to: album.appending(path: "other.mov"), contentIdentifier: UUID().uuidString)
        try await writeVideo(to: album.appending(path: "plain.mov"), contentIdentifier: id)
        let before = try snapshot(album)

        let media = await prepared([album], root: scratch.url("temp"))
        let path = try #require(media.paths.first)
        #expect(
            try FileManager.default.contentsOfDirectory(atPath: path).sorted() == [
                "live.jpg", "other.jpg", "other.mov", "plain.mov",
            ])
        #expect(try snapshot(album) == before)
    }

    @Test func `a name that is taken keeps the HEIC`() async throws {
        let scratch = Scratch()
        let album = scratch.url("Album")
        try FileManager.default.createDirectory(at: album, withIntermediateDirectories: true)
        try writeHEIC(to: album.appending(path: "a.heic"))
        try Data("mine".utf8).write(to: album.appending(path: "a.jpg"))
        try writeHEIC(to: album.appending(path: "b.heic"))
        let media = await prepared([album], root: scratch.url("temp"))
        let clone = URL(fileURLWithPath: try #require(media.paths.first))
        #expect(
            try FileManager.default.contentsOfDirectory(atPath: clone.path).sorted() == [
                "a.heic", "a.jpg", "b.jpg",
            ])
        #expect(try Data(contentsOf: clone.appending(path: "a.jpg")) == Data("mine".utf8))
    }

    @Test func `a link with nothing behind it is not written through`() async throws {
        let scratch = Scratch()
        let album = scratch.url("Album")
        let files = FileManager.default
        try files.createDirectory(at: album, withIntermediateDirectories: true)
        try writeHEIC(to: album.appending(path: "a.heic"))
        let outside = scratch.url("outside.jpg")
        try files.createSymbolicLink(
            at: album.appending(path: "a.jpg"), withDestinationURL: outside)
        try writeHEIC(to: album.appending(path: "b.heic"))
        let media = await prepared([album], root: scratch.url("temp"))
        #expect(media.folder != nil)
        #expect(!files.fileExists(atPath: outside.path))
    }

    @Test func `a package and a folder with no photo go as they are`() async throws {
        let scratch = Scratch()
        let files = FileManager.default
        let package = scratch.url("Thing.app")
        try files.createDirectory(at: package, withIntermediateDirectories: true)
        try writeHEIC(to: package.appending(path: "a.heic"))
        let plain = scratch.url("Plain")
        try files.createDirectory(at: plain, withIntermediateDirectories: true)
        try Data("x".utf8).write(to: plain.appending(path: "a.txt"))
        let root = scratch.url("temp")
        let media = await prepared([package, plain], root: root)
        #expect(media == PreparedMedia(paths: [package.path, plain.path]))
        #expect(!files.fileExists(atPath: root.path))
    }

    @Test func `a package inside a folder is not opened`() async throws {
        let scratch = Scratch()
        let album = try album(scratch)
        let package = album.appending(path: "Thing.app")
        try FileManager.default.createDirectory(at: package, withIntermediateDirectories: true)
        try writeHEIC(to: package.appending(path: "c.heic"))
        let media = await prepared([album], root: scratch.url("temp"))
        let clone = URL(fileURLWithPath: try #require(media.paths.first))
        #expect(FileManager.default.fileExists(atPath: clone.appending(path: "Thing.app/c.heic").path))
    }

    @Test func `a link inside a folder is not followed`() async throws {
        let scratch = Scratch()
        let album = try album(scratch)
        let outside = scratch.url("outside.heic")
        try writeHEIC(to: outside)
        try FileManager.default.createSymbolicLink(
            at: album.appending(path: "link.heic"), withDestinationURL: outside)
        let box = StepBox()
        _ = await MediaConversion.prepare(
            [album.path], receiverReadsHEIF: false, root: scratch.url("temp")
        ) { done, total in box.steps.append([done, total]) }
        #expect(box.steps.last == [2, 2])
    }

    @Test func `a broken photo stays as it is, with no JPEG beside it`() async throws {
        let scratch = Scratch()
        let album = try album(scratch)
        try Data("not an image".utf8).write(to: album.appending(path: "broken.heic"))
        let media = await prepared([album], root: scratch.url("temp"))
        let path = try #require(media.paths.first)
        let names = try FileManager.default.contentsOfDirectory(atPath: path).sorted()
        #expect(names == ["Trip", "a.jpg", "broken.heic"])
    }

    @Test func `Cancel stops inside a folder`() async throws {
        let scratch = Scratch()
        let album = try album(scratch)
        let box = StepBox()
        let task = Task {
            await MediaConversion.prepare(
                [album.path], receiverReadsHEIF: false, root: scratch.url("temp")
            ) { done, total in
                box.steps.append([done, total])
                if done == 1 {
                    box.cancel?()
                }
            }
        }
        box.cancel = { task.cancel() }
        (await task.value).discard()
        #expect(box.steps == [[0, 2], [1, 2]])
    }

    @Test func `a dot-underscore file does not count`() async throws {
        let scratch = Scratch()
        let album = try album(scratch)
        try writeHEIC(to: album.appending(path: "._a.heic"))
        let box = StepBox()
        _ = await MediaConversion.prepare(
            [album.path], receiverReadsHEIF: false, root: scratch.url("temp")
        ) { done, total in box.steps.append([done, total]) }
        #expect(box.steps.last == [2, 2])
    }

    @Test func `a chosen link to a folder is not followed`() async throws {
        let scratch = Scratch()
        let album = try album(scratch)
        let link = scratch.url("link")
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: album)
        let root = scratch.url("temp")
        let media = await prepared([link], root: root)
        #expect(media == PreparedMedia(paths: [link.path]))
    }

    @Test func `a folder that cannot be cloned goes as it is`() async throws {
        let scratch = Scratch()
        let album = try album(scratch)
        // A file where the temp folder should be stops the clone as another volume would.
        let root = scratch.url("temp")
        try Data("x".utf8).write(to: root)
        let box = StepBox()
        let media = await MediaConversion.prepare(
            [album.path], receiverReadsHEIF: false, root: root
        ) { done, total in box.steps.append([done, total]) }
        #expect(media == PreparedMedia(paths: [album.path]))
        #expect(box.steps.last == [2, 2])
    }

    @Test func `the bar counts the photos in folders with the chosen ones`() async throws {
        let scratch = Scratch()
        let album = try album(scratch)
        let photo = scratch.url("c.heic")
        try writeHEIC(to: photo)
        let box = StepBox()
        _ = await MediaConversion.prepare(
            [photo.path, album.path], receiverReadsHEIF: false, root: scratch.url("temp")
        ) { done, total in box.steps.append([done, total]) }
        #expect(box.steps == [[0, 3], [1, 3], [2, 3], [3, 3]])
    }

    @Test func `the send names the folder and removes the clone at the end`() async throws {
        let scratch = Scratch()
        let album = try album(scratch)
        let root = scratch.url("temp")
        let core = FakeCore()
        core.heif = false
        let flow = SendFlow()
        flow.core = core
        flow.tempRoot = root
        flow.start(
            SendItems(paths: [album.path]),
            to: Device(id: "pc", name: "PC", kind: .desktop, status: .paired))
        for _ in 0..<1000 where flow.model?.phase != .waiting {
            try await Task.sleep(for: .milliseconds(2))
        }
        let path = try #require(core.requests.first?.paths?.first)
        #expect(path.hasSuffix("/Album"))
        #expect(path != album.path)
        flow.handle(.ended(TransferEnd(id: 1, direction: "send", state: "done", reason: nil)))
        #expect(flow.model?.phase == .sent(summary: ItemKind.summary([.folder])))
        #expect((try? FileManager.default.contentsOfDirectory(atPath: root.path))?.isEmpty == true)
        #expect(FileManager.default.fileExists(atPath: album.appending(path: "a.HEIC").path))
    }

    @Test func `Cancel in a folder leaves nothing`() async throws {
        let scratch = Scratch()
        let album = try album(scratch)
        let root = scratch.url("temp")
        let core = FakeCore()
        core.heif = false
        let flow = SendFlow()
        flow.core = core
        flow.tempRoot = root
        flow.onChange = { [unowned flow] in
            if case .converting(done: 1, _) = flow.model?.phase {
                flow.cancel()
            }
        }
        let before = try snapshot(album)
        flow.start(
            SendItems(paths: [album.path]),
            to: Device(id: "pc", name: "PC", kind: .desktop, status: .paired))
        func left() -> [String] {
            (try? FileManager.default.contentsOfDirectory(atPath: root.path)) ?? []
        }
        for _ in 0..<500 where flow.model != nil || !left().isEmpty {
            try await Task.sleep(for: .milliseconds(2))
        }
        try await Task.sleep(for: .milliseconds(50))
        #expect(flow.model == nil)
        #expect(core.requests.isEmpty)
        #expect(left().isEmpty)
        #expect(try snapshot(album) == before)
    }
}

@Suite struct SendConversionTests {
    private let device = Device(id: "pc", name: "PC", kind: .desktop, status: .paired)

    /// A flow that records each phase, with a receiver of the given kind.
    private final class Rig {
        let scratch: Scratch
        let core = FakeCore()
        let flow = SendFlow()
        var phases: [SendPhase] = []
        var seen: [String: Bool] = [:]
        var root: URL { scratch.url("temp") }

        init(heif: Bool = false, _ name: String = #function) {
            scratch = Scratch(name)
            core.heif = heif
            flow.core = core
            flow.tempRoot = root
            flow.onChange = { [unowned self] in
                if let phase = flow.model?.phase {
                    phases.append(phase)
                }
            }
            core.onSend = { [unowned self] request in
                for path in request.paths ?? [] {
                    seen[path] = FileManager.default.fileExists(atPath: path)
                }
            }
        }

        var leftovers: [String] {
            (try? FileManager.default.contentsOfDirectory(atPath: root.path)) ?? []
        }

        func settled() async {
            for _ in 0..<1000 {
                switch flow.model?.phase {
                case .preparing, .converting: try? await Task.sleep(for: .milliseconds(2))
                default: return
                }
            }
        }

        func photo(_ name: String = "a.HEIC", id: String? = nil) throws -> URL {
            let url = scratch.url(name)
            try writeHEIC(to: url, contentIdentifier: id)
            return url
        }
    }

    private func end(_ id: UInt64, _ state: String, _ reason: String? = nil) -> CoreEvent {
        .ended(TransferEnd(id: id, direction: "send", state: state, reason: reason))
    }

    @Test func `the panel shows the conversion, then the wait`() async throws {
        let rig = Rig()
        rig.flow.start(SendItems(paths: [try rig.photo().path]), to: device)
        await rig.settled()
        #expect(
            rig.phases == [
                .preparing, .converting(done: 0, total: 1), .converting(done: 1, total: 1),
                .waiting,
            ])
    }

    @Test func `the Ask goes out with the JPEG, which exists until the end`() async throws {
        let rig = Rig()
        let original = try rig.photo()
        rig.flow.start(SendItems(paths: [original.path]), to: device)
        await rig.settled()
        let path = try #require(rig.core.requests.first?.paths?.first)
        #expect(path.hasSuffix("/a.jpg"))
        #expect(rig.seen[path] == true)
        #expect(FileManager.default.fileExists(atPath: path))
        #expect(rig.core.requests.first?.previewJPEG != nil)

        rig.flow.handle(end(1, "done"))
        #expect(rig.flow.model?.phase == .sent(summary: ItemKind.summary([.photo])))
        #expect(rig.leftovers.isEmpty)
        #expect(FileManager.default.fileExists(atPath: original.path))
    }

    @Test func `a receiver with HEIF sees no conversion`() async throws {
        let rig = Rig(heif: true)
        let original = try rig.photo()
        rig.flow.start(SendItems(paths: [original.path]), to: device)
        await rig.settled()
        #expect(rig.phases == [.preparing, .waiting])
        #expect(rig.core.requests.first?.paths == [original.path])
        #expect(rig.leftovers.isEmpty)
    }

    @Test func `a Live Photo counts as one photo`() async throws {
        let rig = Rig()
        let id = UUID().uuidString
        let still = try rig.photo(id: id)
        let video = rig.scratch.url("a.MOV")
        try await writeVideo(to: video, contentIdentifier: id)
        rig.flow.start(SendItems(paths: [still.path, video.path]), to: device)
        await rig.settled()
        #expect(rig.core.requests.first?.paths?.count == 1)
        rig.flow.handle(end(1, "done"))
        #expect(rig.flow.model?.phase == .sent(summary: ItemKind.summary([.photo])))
    }

    @Test(arguments: [
        ("declined", nil), ("timed_out", nil), ("cancelled", nil), ("failed", "connection"),
    ] as [(String, String?)])
    func `any ending removes the copies`(state: String, reason: String?) async throws {
        let rig = Rig(heif: false, "ending-\(state)")
        rig.flow.start(SendItems(paths: [try rig.photo().path]), to: device)
        await rig.settled()
        #expect(rig.leftovers.count == 1)
        rig.flow.handle(end(1, state, reason))
        #expect(rig.leftovers.isEmpty)
    }

    @Test func `Cancel after the Ask removes the copies at the ending`() async throws {
        let rig = Rig()
        rig.flow.start(SendItems(paths: [try rig.photo().path]), to: device)
        await rig.settled()
        rig.flow.cancel()
        #expect(rig.leftovers.count == 1)
        rig.flow.handle(end(1, "cancelled"))
        #expect(rig.flow.model == nil)
        #expect(rig.leftovers.isEmpty)
    }

    @Test func `a refused send removes the copies`() async throws {
        let rig = Rig()
        rig.core.answers = [.failure(CoreDevice.Failure(code: OSPREY_ERR_INTERNAL))]
        rig.flow.start(SendItems(paths: [try rig.photo().path]), to: device)
        await rig.settled()
        #expect(rig.core.requests.count == 1)
        #expect(rig.leftovers.isEmpty)
    }

    @Test func `a device that left during the conversion removes the copies`() async throws {
        let rig = Rig()
        let items = SendItems(paths: [try rig.photo().path])
        rig.flow.onChange = { [unowned rig] in
            if case .converting(done: 1, _) = rig.flow.model?.phase {
                rig.core.reachable = false
            }
        }
        rig.flow.start(items, to: device)
        await rig.settled()
        #expect(rig.core.requests.isEmpty)
        #expect(
            rig.flow.model?.phase == .failed(reason: UIString.failedConnection.text, canRetry: true))
        #expect(rig.leftovers.isEmpty)
    }

    @Test func `Cancel during the conversion sends nothing and leaves nothing`() async throws {
        let rig = Rig()
        let second = try rig.photo("b.heic")
        let items = SendItems(paths: [try rig.photo().path, second.path])
        rig.flow.onChange = { [unowned rig] in
            if case .converting(done: 1, _) = rig.flow.model?.phase {
                rig.flow.cancel()
            }
        }
        rig.flow.start(items, to: device)
        for _ in 0..<500 where rig.flow.model != nil || !rig.leftovers.isEmpty {
            try await Task.sleep(for: .milliseconds(2))
        }
        try await Task.sleep(for: .milliseconds(50))
        #expect(rig.flow.model == nil)
        #expect(rig.core.requests.isEmpty)
        #expect(rig.leftovers.isEmpty)
    }

    @Test func `a retry converts again from the original`() async throws {
        let rig = Rig()
        let original = try rig.photo()
        rig.flow.start(SendItems(paths: [original.path]), to: device)
        await rig.settled()
        rig.flow.handle(end(1, "failed", "connection"))
        #expect(rig.leftovers.isEmpty)

        rig.flow.retry()
        await rig.settled()
        let paths = rig.core.requests.compactMap { $0.paths?.first }
        #expect(paths.count == 2)
        #expect(paths[0] != paths[1])
        #expect(paths[1] != original.path)
        #expect(rig.seen[paths[1]] == true)
        #expect(rig.leftovers.count == 1)
    }

    @Test func `the view has the sketch's bar, line and one button`() {
        let view = TransferView(model: .sample(.converting(done: 1, total: 4)))
        let waiting = TransferView(model: .sample(.waiting))
        let moving = TransferView(model: .sample(.moving(.sample)))
        #expect(view.frame.height == moving.frame.height)
        #expect(view.frame.height > waiting.frame.height)
        #expect(view.subviews.compactMap { $0 as? ActionButton }.count == 1)
        let bar = view.subviews.compactMap { $0 as? ProgressBar }.first
        #expect(bar?.fraction == 0.25)
        #expect(view.model.detail == UIString.transferConverting.text)
    }

    @Test func `each photo goes into the view on show, so Cancel survives`() {
        let view = TransferView(model: .sample(.converting(done: 0, total: 2)))
        let next = SendModel.sample(.converting(done: 1, total: 2))
        #expect(view.takes(next))
        view.model = next
        #expect(view.subviews.compactMap { $0 as? ProgressBar }.first?.fraction == 0.5)
        #expect(!view.takes(.sample(.waiting)))
        #expect(!TransferView(model: .sample(.preparing)).takes(next))
    }

    @Test func `the ring stays empty until bytes move`() {
        #expect(SendModel.sample(.converting(done: 1, total: 2)).ring == 0)
        #expect(SendPhase.converting(done: 1, total: 2).isActive)
    }
}
