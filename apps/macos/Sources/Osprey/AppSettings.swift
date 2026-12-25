import AppKit

/// The panel's own light or dark choice, over the system's appearance.
enum PanelTheme: String {
    case light
    case dark

    var opposite: PanelTheme { self == .light ? .dark : .light }

    var appearance: NSAppearance? { NSAppearance(named: self == .dark ? .darkAqua : .aqua) }

    /// The theme of `appearance`, as its views draw.
    init(of appearance: NSAppearance) {
        self = appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua ? .dark : .light
    }

    /// What the panel shows: the choice, else the system's.
    static func shown(system: PanelTheme, choice: PanelTheme?) -> PanelTheme {
        choice ?? system
    }

    /// The choice after a press on the head's theme button, which turns what shows to the other
    /// theme. A choice equal to the system's is no choice, so the panel follows the system again
    /// from then on. `glyph.rs`'s `Theme::flipped` is the same rule on Windows.
    static func flipped(system: PanelTheme, choice: PanelTheme?) -> PanelTheme? {
        let next = shown(system: system, choice: choice).opposite
        return next == system ? nil : next
    }
}

/// What a person set, in the settings view.
struct AppSettings {
    private static let receiveFolderKey = "receiveFolder"
    private static let themeKey = "theme"

    /// Nil follows the system's appearance.
    var theme: PanelTheme? {
        get { defaults.string(forKey: Self.themeKey).flatMap(PanelTheme.init(rawValue:)) }
        nonmutating set { defaults.set(newValue?.rawValue, forKey: Self.themeKey) }
    }

    var defaults = UserDefaults.standard

    /// The core reads this at its start, and `osprey_set_destination` tells it of a change.
    var receiveFolder: String? {
        get { defaults.string(forKey: Self.receiveFolderKey) }
        nonmutating set { defaults.set(newValue, forKey: Self.receiveFolderKey) }
    }

    /// Nil when nothing was chosen, or the folder is gone, as on a disk that is not attached. A
    /// missing destination refuses every Ask before anyone sees it, so Downloads takes over.
    var usableReceiveFolder: String? {
        var isFolder: ObjCBool = false
        guard let path = receiveFolder,
            FileManager.default.fileExists(atPath: path, isDirectory: &isFolder),
            isFolder.boolValue
        else { return nil }
        return path
    }
}
