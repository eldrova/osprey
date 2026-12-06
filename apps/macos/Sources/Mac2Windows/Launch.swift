/// What the command line asks for. Single-dash pairs such as `-AppleLanguages (tr)` belong to
/// the system and are ignored here.
enum Launch: Equatable {
    case app(AppOptions)
    case selfTest
    case render(RenderRequest)

    struct UsageError: Error, Equatable {
        let message: String
    }

    static let usage = "usage: Mac2Windows [--render-state <\(RenderState.names)> "
        + "--appearance <light|dark> --out <png>] [--self-test] "
        + "[--data-dir <path> "
        + "[--discovery-probe <seconds>\(actingUsage)] "
        + "[--idle-probe <seconds>]]"

    // The probes that act for the app with no person there: they send to a stranger, accept
    // every Ask, or pair. Any local process can start the bundle with arguments and borrow its
    // Local Network grant, so only a debug build has them. A release build refuses them as
    // unknown options, prints the usage and exits 64 before anything starts.
    #if DEBUG
    private static let actingUsage = " [--send-probe <path>] [--accept-probe] "
        + "[--show-code-probe <path> [--auto-accept-probe]] [--enter-code-probe <path>]"
    private static let actingOptions = ["--send-probe", "--show-code-probe", "--enter-code-probe"]
    private static let actingSwitches: Set = ["--accept-probe", "--auto-accept-probe"]
    #else
    private static let actingUsage = ""
    private static let actingOptions: [String] = []
    private static let actingSwitches: Set<String> = []
    #endif

    private static let renderOptions = ["--render-state", "--appearance", "--out"]
    private static let appOptions = ["--data-dir", "--discovery-probe", "--idle-probe"] + actingOptions

    static func parse(_ arguments: [String]) -> Result<Launch, UsageError> {
        var options: [String: String] = [:]
        var selfTest = false
        var switches: Set<String> = []
        var rest = arguments[...]
        while let argument = rest.popFirst() {
            guard argument.hasPrefix("--") else { continue }
            if argument == "--self-test" {
                selfTest = true
                continue
            }
            if actingSwitches.contains(argument) {
                switches.insert(argument)
                continue
            }
            guard (renderOptions + appOptions).contains(argument) else {
                return .failure(UsageError(message: "unknown option \(argument)"))
            }
            guard let value = rest.popFirst(), !value.hasPrefix("--") else {
                return .failure(UsageError(message: "\(argument) needs a value"))
            }
            options[argument] = value
        }

        let render = !options.keys.filter(renderOptions.contains).isEmpty
        let app = !switches.isEmpty || !options.keys.filter(appOptions.contains).isEmpty
        if selfTest, render || app {
            return .failure(UsageError(message: "--self-test takes no other option"))
        }
        if selfTest {
            return .success(.selfTest)
        }
        if render, app {
            return .failure(UsageError(message: "render options stand alone"))
        }
        if !render {
            return parseApp(options, switches: switches)
        }
        guard let stateName = options["--render-state"] else {
            return .failure(UsageError(message: "--render-state is required"))
        }
        guard let state = RenderState(rawValue: stateName) else {
            return .failure(UsageError(message: "unknown state \(stateName)"))
        }
        guard let appearanceName = options["--appearance"] else {
            return .failure(UsageError(message: "--appearance is required"))
        }
        guard let appearance = RenderAppearance(rawValue: appearanceName) else {
            return .failure(UsageError(message: "unknown appearance \(appearanceName)"))
        }
        guard let out = options["--out"], !out.isEmpty else {
            return .failure(UsageError(message: "--out is required"))
        }
        return .success(.render(RenderRequest(state: state, appearance: appearance, out: out)))
    }
}

private extension Launch {
    static func parseApp(
        _ options: [String: String], switches: Set<String>
    ) -> Result<Launch, UsageError> {
        var app = AppOptions()
        if let path = options["--data-dir"] {
            guard !path.isEmpty else {
                return .failure(UsageError(message: "--data-dir needs a path"))
            }
            app.dataDir = path
        }
        if let seconds = options["--discovery-probe"] {
            guard let value = Int(seconds), (1...AppOptions.longestProbe).contains(value) else {
                return .failure(
                    UsageError(message: "--discovery-probe takes 1 to \(AppOptions.longestProbe)"))
            }
            // A probe is one of several instances, so it must not share the app's folder.
            guard app.dataDir != nil else {
                return .failure(UsageError(message: "--discovery-probe needs --data-dir"))
            }
            app.probeSeconds = value
        }
        if let seconds = options["--idle-probe"] {
            guard let value = Int(seconds), (1...AppOptions.longestIdle).contains(value) else {
                return .failure(
                    UsageError(message: "--idle-probe takes 1 to \(AppOptions.longestIdle)"))
            }
            guard app.dataDir != nil else {
                return .failure(UsageError(message: "--idle-probe needs --data-dir"))
            }
            // A discovery probe acts, so it is not idle.
            guard app.probeSeconds == nil else {
                return .failure(UsageError(message: "--idle-probe stands alone"))
            }
            app.idleSeconds = value
        }
        #if DEBUG
        if let path = options["--send-probe"] {
            guard app.probeSeconds != nil, !path.isEmpty else {
                return .failure(UsageError(message: "--send-probe needs --discovery-probe"))
            }
            app.sendPath = path
        }
        if switches.contains("--accept-probe") {
            guard app.probeSeconds != nil else {
                return .failure(UsageError(message: "--accept-probe needs --discovery-probe"))
            }
            app.acceptsAsks = true
        }
        for (option, keyPath) in [
            ("--show-code-probe", \AppOptions.showCodeFile),
            ("--enter-code-probe", \AppOptions.enterCodeFile),
        ] {
            guard let path = options[option] else { continue }
            guard app.probeSeconds != nil, !path.isEmpty else {
                return .failure(UsageError(message: "\(option) needs --discovery-probe"))
            }
            app[keyPath: keyPath] = path
        }
        if switches.contains("--auto-accept-probe") {
            guard app.showCodeFile != nil else {
                return .failure(UsageError(message: "--auto-accept-probe needs --show-code-probe"))
            }
            app.autoAcceptsPaired = true
        }
        #endif
        return .success(.app(app))
    }
}

/// What a normal run can change. None of these is for a person's everyday use.
struct AppOptions: Equatable {
    static let longestProbe = 60
    /// `scripts/measure-macos.sh` needs a settle time and a 60 s window.
    static let longestIdle = 300

    /// A folder of its own, for a second instance on one Mac.
    var dataDir: String?
    /// Runs as a discovery probe, and exits after this long. It turns visible and logs what it
    /// finds, on an identity of its own, but sends, accepts and pairs only in a debug build.
    var probeSeconds: Int?
    #if DEBUG
    /// A probe sends this to the first peer it can, through the panel's own path.
    var sendPath: String?
    /// A probe answers yes to every Ask.
    var acceptsAsks = false
    /// A probe shows a code, and writes it to this file for the other probe.
    var showCodeFile: String?
    /// A probe types the code in this file for the first visible device.
    var enterCodeFile: String?
    /// A probe that shows a code turns auto-accept on for the device that pairs with it.
    var autoAcceptsPaired = false
    #endif
    /// Runs as the app does with `--data-dir`, asks for no permission, and exits after this
    /// long. `scripts/measure-macos.sh` measures this run.
    var idleSeconds: Int?

    /// A probe names itself after its process, so it never passes for this Mac on the network.
    var isProbe: Bool {
        probeSeconds != nil || idleSeconds != nil
    }
}

/// How `AppDelegate` starts. `selfTest` starts no core.
enum AppMode {
    case run(AppOptions)
    case selfTest
}

struct RenderRequest: Equatable {
    let state: RenderState
    let appearance: RenderAppearance
    let out: String
}

/// The states `--render-state` can draw. Later stories add the rest of docs/ui-sketch.html.
enum RenderState: String, CaseIterable {
    case idle
    case empty
    /// More devices than fit, with the hard names, in `IdleModel.crowded`.
    case crowded
    /// `idle` under Reduce Transparency.
    case solid
    /// Files dropped on the icon, with two devices to choose from.
    case pick
    /// `idle` with files over the panel.
    case hot
    /// The sketch's pairing view: a code to enter on the other device.
    case pairCode = "pair-code"
    /// `pair-code` with a device to type a code for.
    case pairNearby = "pair-nearby"
    case pairEntry = "pair-entry"
    /// Some digits typed, then a wrong code.
    case pairEntryPartial = "pair-entry-partial"
    case pairEntryFailed = "pair-entry-failed"
    case pairWorking = "pair-working"
    case pairDone = "pair-done"
    case pairFailed = "pair-failed"
    /// Devices with the hard names, a switch on, and a refused change.
    case settings
    case settingsEmpty = "settings-empty"
    case settingsFailed = "settings-failed"
    /// The login item waits for a person in System Settings.
    case settingsLogin = "settings-login"
    /// The first device's name in its rename field.
    case settingsRename = "settings-rename"
    case preparing
    /// Photos turning into JPEGs for a receiver with no HEIF, before the wait.
    case converting
    case waiting
    case transfer
    case sent
    case declined
    case failed
    /// `failed` with the longest kind of reason, and nothing to try again.
    case failedLong = "failed-long"
    /// The status item's ring at four points of a transfer.
    case ring
    /// Three photos with a preview.
    case incoming
    /// A short text: an Ask with no preview at all, so only its kind and size.
    case incomingShortText = "incoming-short-text"
    /// A longer text, with the start of it.
    case incomingText = "incoming-text"
    case incomingLink = "incoming-link"
    /// A file from a peer in the 10-minute mode.
    case incomingUnpaired = "incoming-unpaired"
    case receiving
    case done
    /// Only text came, so there is no folder to open.
    case doneText = "done-text"
    /// A link, which only a press opens.
    case doneLink = "done-link"
    /// Files, text and a link in one transfer, with every line and button a result can have.
    case doneMixed = "done-mixed"
    case receiveFailed = "receive-failed"
    case receiveCancelled = "receive-cancelled"

    static var names: String {
        allCases.map(\.rawValue).joined(separator: "|")
    }
}

enum RenderAppearance: String {
    case light
    case dark
}
