import AppKit
import ApplicationServices

/// Lets a paired PC use this Mac's keyboard and mouse (docs/protocol.md section 5.11): tells the
/// core whether this Mac can be controlled, hands it the injector, and follows the sessions.
///
/// The core takes a session only from a paired device whose switch is on, and only while
/// `controllable`, which follows Accessibility (without it the system drops posted events) and
/// the screen lock: nobody drives a locked Mac, or one whose session another user has taken.
final class RemoteControl {
    let injector = InputInjector()
    /// Running sessions, by the core's id, with the device each came from.
    private(set) var sessions: [UInt64: String] = [:]
    /// After a session starts or ends, or Accessibility changes.
    var onChange: (() -> Void)?
    private weak var core: CoreDevice?
    /// Live as long as the app, as this object does. Their blocks hold `self` weakly.
    private var observers: [NSObjectProtocol] = []
    /// Replaced in tests.
    var screenIsLocked: () -> Bool = { ScreenLock.isLocked }
    /// False while another user has the console (fast user switching).
    private var sessionActive = true

    /// Whether the system lets this app post events now. Asks nothing of the person.
    var trusted: Bool {
        AXIsProcessTrusted()
    }

    /// Whether a session may run now: posting is allowed, the screen is unlocked and this user
    /// has the console.
    var controllable: Bool {
        trusted && sessionActive && !screenIsLocked()
    }

    func attach(_ core: CoreDevice) {
        self.core = core
        injector.prepare()
        core.setInput(injector)
        refresh()
        let distributed = DistributedNotificationCenter.default()
        // Posted when the Accessibility list changes, so a grant in System Settings counts
        // without a restart. The list changes a moment before the check sees it.
        observers.append(distributed.addObserver(
            forName: Notification.Name("com.apple.accessibility.api"), object: nil, queue: .main
        ) { [weak self] _ in
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) {
                MainActor.assumeIsolated { self?.refresh() }
            }
        })
        // A lock ends every session at once and refuses new ones until the unlock. The core
        // turns a session away only at `ControlStart`, so the running ones are cancelled here.
        observers.append(distributed.addObserver(
            forName: Notification.Name("com.apple.screenIsLocked"), object: nil, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated { self?.stopAll() }
        })
        observers.append(distributed.addObserver(
            forName: Notification.Name("com.apple.screenIsUnlocked"), object: nil, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated { self?.refresh() }
        })
        let workspace = NSWorkspace.shared.notificationCenter
        observers.append(workspace.addObserver(
            forName: NSWorkspace.sessionDidResignActiveNotification, object: nil, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.sessionActive = false
                self?.stopAll()
            }
        })
        observers.append(workspace.addObserver(
            forName: NSWorkspace.sessionDidBecomeActiveNotification, object: nil, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.sessionActive = true
                self?.refresh()
            }
        })
    }

    /// Reads Accessibility and the lock again and tells the core. Also runs on each panel open.
    func refresh() {
        core?.setControllable(controllable)
        onChange?()
    }

    /// Refuses new sessions and ends the running ones, for a lock or a user switch.
    private func stopAll() {
        core?.setControllable(false)
        endAll()
        onChange?()
    }

    func handle(_ event: CoreEvent) {
        switch event {
        case .controlStarted(let id, let deviceID):
            sessions[id] = deviceID
            // One accepted in the moment before a lock was seen.
            guard controllable else {
                stopAll()
                return
            }
            injector.prepare()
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
