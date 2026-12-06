import Foundation
import Testing

@testable import Mac2Windows

@Suite struct StringsTests {
    private static let root = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()
        .deletingLastPathComponent()
        .deletingLastPathComponent()
        .deletingLastPathComponent()
        .deletingLastPathComponent()

    private func table(_ language: String) throws -> [String: String] {
        let url = Self.root.appendingPathComponent(
            "apps/macos/Resources/\(language).lproj/Localizable.strings")
        return try #require(NSDictionary(contentsOf: url) as? [String: String])
    }

    @Test func `the generated files match strings/`() throws {
        let check = Process()
        check.executableURL = URL(fileURLWithPath: "/usr/bin/python3")
        check.arguments = [Self.root.appendingPathComponent("scripts/gen-strings.py").path, "--check"]
        try check.run()
        check.waitUntilExit()
        #expect(check.terminationStatus == 0)
    }

    @Test func `both tables have the keys of the enum`() throws {
        let keys = Set(UIString.allCases.map(\.rawValue))
        #expect(Set(try table("en").keys) == keys)
        #expect(Set(try table("tr").keys) == keys)
    }

    @Test func `every format has the values of its key`() throws {
        for language in StringTable.languages {
            let table = try table(language)
            for key in UIString.allCases {
                let text = try #require(table[key.rawValue])
                let uses = text.matches(of: /%(\d+)\$@/).map { Int($0.1) }
                #expect(Set(uses).count == key.placeholderCount, "\(key) in \(language)")
                #expect(!uses.contains(where: { ($0 ?? 0) > key.placeholderCount }))
            }
        }
    }

    @Test func `no key is missing from either language`() throws {
        let resources = try #require(Bundle(url: StringTable.sourceResources))
        #expect(StringTable.missingKeys(in: resources, language: "en").isEmpty)
        #expect(StringTable.missingKeys(in: resources, language: "tr").isEmpty)
    }

    @Test func `a missing language reports every key`() throws {
        let resources = try #require(Bundle(url: StringTable.sourceResources))
        let missing = StringTable.missingKeys(in: resources, language: "de")
        #expect(missing.count == UIString.allCases.count)
    }

    @Test func `a key resolves without a bundle`() {
        #expect(UIString.idleDevices.text != UIString.idleDevices.rawValue)
    }

    @Test func `the two languages hold different text`() throws {
        #expect(try table("en")["idle.devices"] == "Devices")
        #expect(try table("tr")["idle.devices"] == "Cihazlar")
    }

    @Test func `a value goes where the language puts it, and is not a format`() throws {
        let format = try #require(try table("tr")["incoming.wants_to_send"])
        #expect(String(format: format, arguments: ["%@ %n"]) == "%@ %n göndermek istiyor")
    }

    @Test(arguments: [
        (["tr-TR"], "tr"),
        (["en-TR", "tr-TR"], "en"),
        (["fr-FR", "tr-TR"], "tr"),
        (["fr-FR"], "en"),
    ])
    func `the first shipped language wins`(preferred: [String], language: String) {
        let picked = Bundle.preferredLocalizations(
            from: StringTable.languages, forPreferences: preferred)
        #expect(picked.first == language)
    }
}

@Suite struct LocaleFormatTests {
    private let turkish = Locale(identifier: "tr_TR")
    private let american = Locale(identifier: "en_US")
    // English text with a Turkish region, which is how this Mac is set up.
    private let mixed = Locale(identifier: "en_TR")

    /// Foundation may use a no-break space before the unit.
    private func plain(_ text: String) -> String {
        text.replacing("\u{a0}", with: " ").replacing("\u{202f}", with: " ")
    }

    @Test func `the sketch's size follows the locale`() {
        #expect(plain(LocaleFormat.size(24_600_000, locale: turkish)) == "24,6 MB")
        #expect(plain(LocaleFormat.size(24_600_000, locale: american)) == "24.6 MB")
        #expect(plain(LocaleFormat.size(24_600_000, locale: mixed)) == "24,6 MB")
    }

    @Test func `small sizes use the locale's word`() {
        #expect(plain(LocaleFormat.size(512, locale: turkish)) == "512 bayt")
        #expect(plain(LocaleFormat.size(512, locale: american)) == "512 bytes")
        #expect(LocaleFormat.size(0, locale: american).hasPrefix("0"))
    }

    @Test func `counts use the locale's groups`() {
        #expect(LocaleFormat.count(12_800, locale: turkish) == "12.800")
        #expect(LocaleFormat.count(12_800, locale: american) == "12,800")
        #expect(LocaleFormat.count(12_800, locale: mixed) == "12.800")
        #expect(LocaleFormat.count(7, locale: turkish) == "7")
    }

    @Test func `the default is the user's own locale`() {
        #expect(LocaleFormat.count(12_800) == LocaleFormat.count(12_800, locale: .current))
        #expect(LocaleFormat.size(24_600_000) == LocaleFormat.size(24_600_000, locale: .current))
    }

    @Test func `plural picks the form and formats the count`() {
        let one = UIString.plural(1, one: .itemsFileOne, other: .itemsFileOther, locale: american)
        let many = UIString.plural(
            12_800, one: .itemsFileOne, other: .itemsFileOther, locale: american)
        #expect(one.hasPrefix("1 "))
        #expect(many.hasPrefix("12,800 "))
        #expect(one != many.replacing("12,800", with: "1"))
    }

    @Test func `a labelled function fills its key`() {
        #expect(UIString.doneSent(summary: "@@").contains("@@"))
    }
}
