import Foundation

/// Finds the string table. The app reads `Contents/Resources/<language>.lproj`, and `Bundle`
/// picks the language from the user's ordered list, English when none of it ships.
enum StringTable {
    /// The two languages the apps ship in, and the check that the bundle holds them.
    static let languages = ["en", "tr"]

    static let bundle = locate()

    private static func locate() -> Bundle {
        if Bundle.main.path(forResource: "Localizable", ofType: "strings") != nil {
            return .main
        }
        #if DEBUG
            // `swift test` and a bare debug binary have no bundle. Another bundle follows the
            // main bundle's language, not the user's, so this picks the folder itself.
            let language =
                Bundle.preferredLocalizations(
                    from: languages, forPreferences: Locale.preferredLanguages
                ).first ?? "en"
            let folder = sourceResources.appendingPathComponent("\(language).lproj")
            if let source = Bundle(url: folder) {
                return source
            }
        #endif
        return .main
    }

    #if DEBUG
        /// Only a debug build holds this path, and a release binary runs only from the bundle.
        static let sourceResources = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .appendingPathComponent("Resources")
    #endif

    /// The keys `bundle` has no text for in `language`. Every key, when the language is missing.
    static func missingKeys(in bundle: Bundle, language: String) -> [String] {
        let keys = UIString.allCases.map(\.rawValue)
        guard
            let path = bundle.path(forResource: language, ofType: "lproj"),
            let localized = Bundle(path: path)
        else { return keys }
        return keys.filter { key in
            localized.localizedString(forKey: key, value: nil, table: nil) == key
        }
    }
}

extension UIString {
    /// The text of a key with no placeholders. A key with some has a static function by its
    /// name, in `UIString.generated.swift`, which takes each value by label.
    var text: String {
        StringTable.bundle.localizedString(forKey: rawValue, value: nil, table: nil)
    }

    /// Values go in as arguments, never into the format, so a peer's text cannot act as one.
    func filled(_ values: String...) -> String {
        String(format: text, arguments: values)
    }

    /// `one` for a count of 1 and `other` otherwise, with the count in the user's format.
    static func plural(
        _ count: Int, one: UIString, other: UIString, locale: Locale = .autoupdatingCurrent
    ) -> String {
        (count == 1 ? one : other).filled(LocaleFormat.count(count, locale: locale))
    }
}
