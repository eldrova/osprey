import AVFoundation
import Foundation
import ImageIO
import UniformTypeIdentifiers

/// The paths a send goes out with. `folder` holds the converted copies, and stays nil when
/// nothing was converted, so an original can never be removed through this.
nonisolated struct PreparedMedia: Equatable, Sendable {
    var paths: [String]
    var folder: URL?

    func discard() {
        if let folder {
            try? FileManager.default.removeItem(at: folder)
        }
    }
}

/// Makes photos readable for a receiver with no HEIF decoder (FR-18), among the files a person
/// chose and inside the folders. Everything here reads the disk and may be slow, so none of it
/// runs on the main thread.
nonisolated enum MediaConversion {
    /// Where the copies wait for their transfer to end. `sweep` deletes all of it.
    static let tempRoot = FileManager.default.temporaryDirectory
        .appending(path: "Mac2Windows-media", directoryHint: .isDirectory)
    /// The Apple MakerNote key of a Live Photo's content identifier.
    private static let appleContentIdentifier = "17"
    private static let quality = 0.9

    /// What a folder holds that matters here, in paths relative to it.
    private struct FolderContent {
        var stills: [String] = []
        /// Each video by its path with no extension, in lower case, as a Live Photo's pair of
        /// files share a name up to there.
        var videos: [String: String] = [:]

        static func key(_ relative: String) -> String {
            (relative as NSString).deletingPathExtension.lowercased()
        }
    }

    private enum Job {
        case photo
        case folder(FolderContent)
    }

    /// True when this Mac's ImageIO reads HEIF, which is `heif` in `DiscoverResponse`.
    static var canReadHEIF: Bool {
        (CGImageSourceCopyTypeIdentifiers() as? [String] ?? []).contains(UTType.heic.identifier)
    }

    /// Copies a quit or a crash left behind. A photo's location must not wait in a temp folder.
    static func sweep(root: URL = tempRoot) {
        try? FileManager.default.removeItem(at: root)
    }

    /// Paths to send to a receiver with or without HEIF. A photo that cannot be converted goes as
    /// it is, and its video with it: a person chose them, and the original is at least all there.
    /// Each copy has a folder of its own, so two photos of one name stay two files. A folder with
    /// photos in it goes as a clone, or as it is when it cannot be cloned. `progress` comes before
    /// the first photo, and only when there is one to convert. A cancelled task stops between
    /// photos, and the caller still has to discard what it gets back.
    static func prepare(
        _ paths: [String],
        receiverReadsHEIF: Bool,
        root: URL,
        progress: @escaping @MainActor @Sendable (_ done: Int, _ total: Int) -> Void
    ) async -> PreparedMedia {
        var result = PreparedMedia(paths: paths)
        guard !receiverReadsHEIF else { return result }
        var jobs: [(index: Int, job: Job)] = []
        var total = 0
        for index in paths.indices {
            if isStill(paths[index]) {
                jobs.append((index, .photo))
                total += 1
            } else if let content = content(ofFolder: paths[index]), !content.stills.isEmpty {
                jobs.append((index, .folder(content)))
                total += content.stills.count
            }
        }
        guard total > 0 else { return result }

        let folder = root.appending(path: UUID().uuidString, directoryHint: .isDirectory)
        var identifiers: Set<String> = []
        var converted = 0
        var done = 0
        await progress(0, total)
        for (index, job) in jobs {
            guard !Task.isCancelled else { break }
            let source = URL(fileURLWithPath: paths[index])
            let place = folder.appending(path: "\(index)", directoryHint: .isDirectory)
            switch job {
            case .photo:
                let target = place.appending(
                    path: source.deletingPathExtension().lastPathComponent + ".jpg")
                if convert(source, to: target) {
                    result.paths[index] = target.path
                    converted += 1
                    if let identifier = identifier(ofStill: source) {
                        identifiers.insert(identifier)
                    }
                }
                done += 1
                await progress(done, total)
            case .folder(let content):
                guard let clone = cloned(source, into: place) else {
                    done += content.stills.count
                    await progress(done, total)
                    continue
                }
                result.paths[index] = clone.path
                for relative in content.stills {
                    guard !Task.isCancelled else { break }
                    if await convertInside(clone, relative, videos: content.videos) {
                        converted += 1
                    }
                    done += 1
                    await progress(done, total)
                }
            }
        }
        guard converted > 0 else {
            try? FileManager.default.removeItem(at: folder)
            return PreparedMedia(paths: paths)
        }
        result.folder = folder
        guard !Task.isCancelled else { return result }
        result.paths = await leavingOutVideos(of: identifiers, from: result.paths)
        return result
    }

    /// The photos and videos of a chosen folder, or nil for anything else. The walk goes through
    /// no link and past every `._` file, as the core's `expand` does. A package is one document
    /// to a person, so it stays as it is.
    private static func content(ofFolder path: String) -> FolderContent? {
        let folder = URL(fileURLWithPath: path)
        let kind = try? folder.resourceValues(forKeys: [.isDirectoryKey, .isPackageKey])
        guard kind?.isDirectory == true, kind?.isPackage != true,
            let walker = FileManager.default.enumerator(atPath: folder.path)
        else { return nil }
        var content = FolderContent()
        while let relative = walker.nextObject() as? String, !Task.isCancelled {
            let url = folder.appending(path: relative)
            let values = try? url.resourceValues(
                forKeys: [.isPackageKey, .isRegularFileKey, .contentTypeKey])
            if values?.isPackage == true {
                walker.skipDescendants()
            } else if isStill(url.path) {
                content.stills.append(relative)
            } else if values?.isRegularFile == true,
                MediaPreview.kind(of: values?.contentType) == .video
            {
                content.videos[FolderContent.key(relative)] = relative
            }
        }
        return content
    }

    /// A copy-on-write clone, which costs no disk whatever the folder's size, and which only a
    /// volume with clones can make, the same one as the temp folder. A plain copy of a folder of
    /// any size could fill the disk, so there is no fallback to one.
    private static func cloned(_ source: URL, into place: URL) -> URL? {
        let clone = place.appending(path: source.lastPathComponent, directoryHint: .isDirectory)
        guard
            (try? FileManager.default.createDirectory(at: place, withIntermediateDirectories: true))
                != nil,
            clonefile(source.path, clone.path, UInt32(CLONE_NOFOLLOW)) == 0
        else { return nil }
        return clone
    }

    /// Swaps a photo in a clone for its JPEG, and takes its Live Photo video out. A name that is
    /// taken keeps the HEIC, because the JPEG would replace another file. `attributesOfItem` is
    /// the check that also sees a link with nothing behind it.
    private static func convertInside(
        _ clone: URL, _ relative: String, videos: [String: String]
    ) async -> Bool {
        let files = FileManager.default
        let source = clone.appending(path: relative)
        let target = source.deletingPathExtension().appendingPathExtension("jpg")
        guard (try? files.attributesOfItem(atPath: target.path)) == nil else { return false }
        guard convert(source, to: target) else { return false }
        let identifier = identifier(ofStill: source)
        try? files.removeItem(at: source)
        if let identifier, let video = videos[FolderContent.key(relative)] {
            let url = clone.appending(path: video)
            if await MediaPreview.limited({ await Self.identifier(ofMovie: url) }) == identifier {
                try? files.removeItem(at: url)
            }
        }
        return true
    }

    /// A HEIC or HEIF file. A link or a folder of that name stays what it is, and an image
    /// sequence (`public.heics`) has no one still to stand for it.
    static func isStill(_ path: String) -> Bool {
        let values = try? URL(fileURLWithPath: path)
            .resourceValues(forKeys: [.isRegularFileKey, .contentTypeKey])
        guard values?.isRegularFile == true, let type = values?.contentType else { return false }
        return type.conforms(to: .heic) || type.conforms(to: .heif)
    }

    /// Writes the primary image as a JPEG, with the Exif, GPS and TIFF metadata, the colour
    /// profile, and the orientation as a tag: the pixels stay as they are, or a viewer would turn
    /// them twice. The file dates follow too, because the core sends `mtime` from the disk.
    static func convert(_ source: URL, to target: URL) -> Bool {
        autoreleasepool {
            let files = FileManager.default
            guard
                (try? files.createDirectory(
                    at: target.deletingLastPathComponent(), withIntermediateDirectories: true))
                    != nil,
                let image = CGImageSourceCreateWithURL(source as CFURL, nil),
                CGImageSourceGetCount(image) > 0,
                let jpeg = CGImageDestinationCreateWithURL(
                    target as CFURL, UTType.jpeg.identifier as CFString, 1, nil)
            else { return false }
            let index = CGImageSourceGetPrimaryImageIndex(image)
            let options = [kCGImageDestinationLossyCompressionQuality: quality]
            let metadata = CGImageSourceCopyPropertiesAtIndex(image, index, nil) as? [CFString: Any]
            if metadata?[kCGImagePropertyHasAlpha] as? Bool == true,
                let pixels = CGImageSourceCreateImageAtIndex(image, index, nil).flatMap(onWhite)
            {
                CGImageDestinationAddImage(
                    jpeg,
                    pixels,
                    (metadata ?? [:]).merging(options) { _, option in option } as CFDictionary)
            } else {
                CGImageDestinationAddImageFromSource(jpeg, image, index, options as CFDictionary)
            }
            guard CGImageDestinationFinalize(jpeg) else { return false }
            if let dates = try? files.attributesOfItem(atPath: source.path) {
                let kept = dates.filter { $0.key == .creationDate || $0.key == .modificationDate }
                try? files.setAttributes(kept, ofItemAtPath: target.path)
            }
            return true
        }
    }

    /// JPEG has no alpha, so a transparent photo would turn black. The destination's background
    /// colour does not reach an image from a HEIF source, so this draws it.
    private static func onWhite(_ image: CGImage) -> CGImage? {
        let context = CGColorSpace(name: CGColorSpace.sRGB).flatMap {
            CGContext(
                data: nil,
                width: image.width,
                height: image.height,
                bitsPerComponent: 8,
                bytesPerRow: 0,
                space: $0,
                bitmapInfo: CGImageAlphaInfo.noneSkipLast.rawValue)
        }
        let bounds = CGRect(x: 0, y: 0, width: image.width, height: image.height)
        context?.setFillColor(CGColor(gray: 1, alpha: 1))
        context?.fill(bounds)
        context?.draw(image, in: bounds)
        return context?.makeImage()
    }

    /// The content identifier of a Live Photo's still, or nil for any other photo.
    static func identifier(ofStill url: URL) -> String? {
        guard let source = CGImageSourceCreateWithURL(url as CFURL, nil) else { return nil }
        let index = CGImageSourceGetPrimaryImageIndex(source)
        let properties = CGImageSourceCopyPropertiesAtIndex(source, index, nil) as? [CFString: Any]
        let apple = properties?[kCGImagePropertyMakerAppleDictionary] as? [String: Any]
        return clean(apple?[appleContentIdentifier] as? String)
    }

    /// The content identifier of a Live Photo's video, or nil for any other video.
    static func identifier(ofMovie url: URL) async -> String? {
        let asset = AVURLAsset(url: url)
        guard let metadata = try? await asset.load(.metadata) else { return nil }
        let items = AVMetadataItem.metadataItems(
            from: metadata, filteredByIdentifier: .quickTimeMetadataContentIdentifier)
        guard let item = items.first else { return nil }
        return clean(try? await item.load(.stringValue))
    }

    /// ImageIO pads the MakerNote value to its full size, where the video's value has no padding.
    private static func clean(_ identifier: String?) -> String? {
        let text = identifier?.trimmingCharacters(in: .controlCharacters.union(.whitespaces))
        return text?.isEmpty == false ? text : nil
    }

    /// FR-19 keeps every other video as it is, so only a matching identifier leaves one out. A
    /// video that does not answer in time stays in.
    private static func leavingOutVideos(of identifiers: Set<String>, from paths: [String]) async
        -> [String]
    {
        guard !identifiers.isEmpty else { return paths }
        var kept: [String] = []
        for path in paths {
            let url = URL(fileURLWithPath: path)
            let values = try? url.resourceValues(forKeys: [.isRegularFileKey, .contentTypeKey])
            if values?.isRegularFile == true, MediaPreview.kind(of: values?.contentType) == .video,
                let found = await MediaPreview.limited({ await identifier(ofMovie: url) }),
                identifiers.contains(found)
            {
                continue
            }
            kept.append(path)
        }
        return kept
    }
}
