import Foundation

/// Numbers and sizes in the user's regional format, which is not always the language of the
/// text: a Mac can show English with Turkish number formats, as this one does.
enum LocaleFormat {
    static func count(_ value: Int, locale: Locale = .autoupdatingCurrent) -> String {
        value.formatted(.number.locale(locale))
    }

    /// Finder's rule: 1000 to a unit. Zero stays a number, because this sits next to other sizes.
    static func size(_ bytes: Int64, locale: Locale = .autoupdatingCurrent) -> String {
        bytes.formatted(
            .byteCount(style: .file, spellsOutZero: false).locale(locale))
    }
}
