import AppKit
import UniformTypeIdentifiers

/// A picture on the clipboard, as the pasteboard holds it. `SendFlow`'s preparation makes the
/// PNG the core sends from it, off the main thread.
nonisolated enum ClipboardImage: Equatable, Sendable {
    case png(Data)
    case tiff(Data)
}

/// What a person chose to send.
struct SendItems: Equatable, Sendable {
    var paths: [String] = []
    var texts: [String] = []
    var urls: [String] = []
    /// Only from Send Clipboard, and always alone.
    var image: ClipboardImage?

    var isEmpty: Bool {
        paths.isEmpty && texts.isEmpty && urls.isEmpty && image == nil
    }

    /// The core's own check decides a link. This only keeps text that is plainly not one from
    /// reaching it, and `SendFlow` sends as text what the core refuses.
    static func looksLikeLink(_ text: String) -> Bool {
        let lower = text.lowercased()
        return (lower.hasPrefix("http://") || lower.hasPrefix("https://"))
            && !text.contains(where: \.isWhitespace)
    }

    /// The file URLs on a drag or the clipboard.
    static func files(on pasteboard: NSPasteboard) -> [String] {
        let urls = pasteboard.readObjects(
            forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true])
        return (urls as? [URL] ?? []).map(\.path)
    }

    /// The first of: file URLs, a web link, text, a picture. Nil when none of them is there.
    /// Read only on a person's click, since macOS watches this.
    static func clipboard(_ pasteboard: NSPasteboard) -> SendItems? {
        let paths = files(on: pasteboard)
        if !paths.isEmpty {
            return SendItems(paths: paths)
        }
        let urls = pasteboard.readObjects(forClasses: [NSURL.self]) as? [URL] ?? []
        if let link = urls.first?.absoluteString, looksLikeLink(link) {
            return SendItems(urls: [link])
        }
        if let text = pasteboard.string(forType: .string), !text.isEmpty {
            let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
            return looksLikeLink(trimmed) ? SendItems(urls: [trimmed]) : SendItems(texts: [text])
        }
        // A screenshot to the clipboard leaves a picture and no text. A copy from a page or a
        // document that has both means its text.
        if let png = pasteboard.data(forType: .png) {
            return SendItems(image: .png(png))
        }
        return pasteboard.data(forType: .tiff).map { SendItems(image: .tiff($0)) }
    }
}

/// What one item is, for the words of a summary.
enum ItemKind: Sendable {
    case photo
    case video
    case file
    case folder
    case text
    case link
    /// A clipboard picture.
    case image

    /// Reads the file's metadata, so call this off the main thread.
    nonisolated static func of(path: String) -> ItemKind {
        let keys: Set<URLResourceKey> = [.isDirectoryKey, .contentTypeKey]
        guard let values = try? URL(fileURLWithPath: path).resourceValues(forKeys: keys) else {
            return .file
        }
        if values.isDirectory == true {
            return .folder
        }
        switch MediaPreview.kind(of: values.contentType) {
        case .image: return .photo
        case .video: return .video
        case nil: return .file
        }
    }

    nonisolated static func all(in items: SendItems) -> [ItemKind] {
        items.paths.map(of(path:)) + items.texts.map { _ in .text } + items.urls.map { _ in .link }
            + (items.image == nil ? [] : [.image])
    }

    /// One kind says its name, as in "3 photos", and a mix says "4 items".
    static func summary(_ kinds: [ItemKind], locale: Locale = .autoupdatingCurrent) -> String {
        let (one, other): (UIString, UIString)
        switch Set(kinds).count == 1 ? kinds.first : nil {
        case .photo: (one, other) = (.itemsPhotoOne, .itemsPhotoOther)
        case .video: (one, other) = (.itemsVideoOne, .itemsVideoOther)
        case .file: (one, other) = (.itemsFileOne, .itemsFileOther)
        case .folder: (one, other) = (.itemsFolderOne, .itemsFolderOther)
        case .text: (one, other) = (.itemsTextOne, .itemsTextOther)
        case .link: (one, other) = (.itemsLinkOne, .itemsLinkOther)
        case .image: (one, other) = (.itemsImageOne, .itemsImageOther)
        case nil: (one, other) = (.itemsItemOne, .itemsItemOther)
        }
        return UIString.plural(kinds.count, one: one, other: other, locale: locale)
    }
}
