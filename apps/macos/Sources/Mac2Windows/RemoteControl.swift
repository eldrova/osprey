import AppKit
import ApplicationServices

/// Lets a paired PC use this Mac's keyboard and mouse (docs/protocol.md section 5.11): tells the
/// core whether this Mac can be controlled, hands it the injector, and follows the sessions.
///
/// The core takes a session only from a paired device whose switch is on, and only while
/// `controllable`, which follows Accessibility: without it the system drops posted events.
final class RemoteControl {
    let injector = InputInjector()
    /// Running sessions, by the core's id, with the device each came from.
    private(set) var sessions: [UInt64: String] = [:]
    /// After a session starts or ends, or Accessibility changes.
    var onChange: (() -> Void)?
    private weak var core: CoreDevice?
    /// Lives as long as the app, as this object does. Its block holds `self` weakly.
    private var observer: NSObjectProtocol?

    /// Whether the system lets this app post events now. Asks nothing of the person.
    var trusted: Bool {
        AXIsProcessTrusted()
    }

    func attach(_ core: CoreDevice) {
        self.core = core
        injector.prepare()
        core.setInput(injector)
        refresh()
        // Posted when the Accessibility list changes, so a grant in System Settings counts
        // without a restart. The list changes a moment before the check sees it.
        observer = DistributedNotificationCenter.default().addObserver(
            forName: Notification.Name("com.apple.accessibility.api"), object: nil, queue: .main
        ) { [weak self] _ in
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) {
                MainActor.assumeIsolated { self?.refresh() }
            }
        }
    }

    /// Reads Accessibility again and tells the core. Also runs on each panel open.
    func refresh() {
        core?.setControllable(trusted)
        onChange?()
    }

    func handle(_ event: CoreEvent) {
        switch event {
        case .controlStarted(let id, let deviceID):
            injector.prepare()
            sessions[id] = deviceID
            onChange?()
        case .controlEnded(let end) where end.direction == "controlled":
            guard sessions.removeValue(forKey: end.id) != nil else { return }
            if sessions.isEmpty {
                injector.reset()
            }
            onChange?()
        default:
            break
        }
    }

    /// Ends every session from this side.
    func endAll() {
        for id in sessions.keys {
            core?.cancel(id)
        }
    }

    /// Lists the app under Accessibility and shows the system's prompt. Only after a person
    /// turned control on: never from a check or a probe.
    func askForAccess() {
        // The value of `kAXTrustedCheckOptionPrompt`, a global that Swift 6 will not read.
        _ = AXIsProcessTrustedWithOptions(["AXTrustedCheckOptionPrompt": true] as CFDictionary)
    }
}
