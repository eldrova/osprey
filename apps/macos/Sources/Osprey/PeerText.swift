import Foundation

/// Text a peer chose, made safe to show. `text` is the only way to read it, so a view cannot
/// show the raw string by accident.
///
/// Bidirectional controls would let a sender reorder what a person reads, as in a name that
/// shows `gpj.exe` for `exe.jpg`. Removing them comes first, because an isolate alone can be
/// closed early by a PDI inside it. Line breaks and other controls become spaces, since all
/// peer text is on one line. Joiners stay: emoji and Persian need them.
struct PeerText: Equatable {
    /// How a line of peer text sets its direction.
    enum Direction: Equatable {
        /// By its first strong character, for a name that may be in any script.
        case firstStrong
        /// For a file name or a link. One right-to-left character would otherwise turn the whole
        /// line, with no control character in it, and move the real extension to the left.
        case leftToRight
    }

    /// The cleaned text, for sorting and for checking that anything is left. Empty when nothing
    /// in it draws, so a fallback runs for a name made of blanks.
    let plain: String
    private let direction: Direction

    init(_ raw: String, direction: Direction = .firstStrong) {
        self.direction = direction
        var scalars = String.UnicodeScalarView()
        for scalar in raw.unicodeScalars {
            if Self.isBidiControl(scalar) {
                continue
            }
            let controlLike = [.control, .lineSeparator, .paragraphSeparator]
                .contains(scalar.properties.generalCategory)
            scalars.append(controlLike ? " " : scalar)
        }
        let cleaned = String(scalars).trimmingCharacters(in: .whitespacesAndNewlines)
        plain = cleaned.unicodeScalars.contains(where: Self.hasInk) ? cleaned : ""
    }

    /// In an isolate, so a name in the middle of a sentence or a label cannot move the words
    /// around it.
    var text: String {
        let open = direction == .firstStrong ? "\u{2068}" : "\u{2066}"
        return "\(open)\(plain)\u{2069}"
    }

    /// A title is one line, and Turkish puts the verb after the name, so a long name must not cut
    /// the rest of the sentence off.
    static let titleLength = 20

    /// The same text cut to `titleLength` characters, for a sentence that is one line.
    var forTitle: PeerText {
        guard plain.count > Self.titleLength else { return self }
        return PeerText("\(plain.prefix(Self.titleLength - 1))…", direction: direction)
    }

    /// False for what draws nothing: the blanks, the fillers and marks with no base.
    private static func hasInk(_ scalar: Unicode.Scalar) -> Bool {
        // The Braille blank and the object replacement character count as symbols.
        if scalar.value == 0x2800 || scalar.value == 0xFFFC || scalar.properties.isDefaultIgnorableCodePoint {
            return false
        }
        switch scalar.properties.generalCategory {
        case .uppercaseLetter, .lowercaseLetter, .titlecaseLetter, .modifierLetter, .otherLetter,
            .decimalNumber, .letterNumber, .otherNumber,
            .connectorPunctuation, .dashPunctuation, .openPunctuation, .closePunctuation,
            .initialPunctuation, .finalPunctuation, .otherPunctuation,
            .mathSymbol, .currencySymbol, .modifierSymbol, .otherSymbol:
            return true
        default:
            return false
        }
    }

    private static func isBidiControl(_ scalar: Unicode.Scalar) -> Bool {
        switch scalar.value {
        case 0x061C, 0x200E, 0x200F, 0x202A...0x202E, 0x2066...0x206F:
            // 2066 to 2069 are the isolates, and 206A to 206F are deprecated format controls
            // that nothing has a use for.
            return true
        default:
            return false
        }
    }
}
