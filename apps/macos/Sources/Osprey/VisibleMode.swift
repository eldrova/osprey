import Foundation

/// Runs `work` once after a delay, and returns what stops it. It counts wall-clock time, so ten
/// minutes that pass during a sleep still count: the core's own limit may stop while asleep.
enum Deadline {
    typealias Schedule = @MainActor (TimeInterval, @escaping () -> Void) -> () -> Void

    static func after(_ delay: TimeInterval, _ work: @escaping () -> Void) -> () -> Void {
        let item = DispatchWorkItem {
            MainActor.assumeIsolated { work() }
        }
        DispatchQueue.main.asyncAfter(wallDeadline: .now() + delay, execute: item)
        return { item.cancel() }
    }
}

/// The part of the core the 10-minute switch uses.
protocol VisibleCore: AnyObject {
    func setVisible(_ visible: Bool)
}

/// The 10-minute switch. `osprey.h` says the core ends visible mode without an event, so this holds
/// the timer that turns the switch and the DNS-SD record off with it.
final class VisibleMode {
    static let lifetime: TimeInterval = 600

    /// A switch pressed before the core is up takes effect when it arrives.
    weak var core: VisibleCore? {
        didSet {
            if isOn {
                core?.setVisible(true)
            }
        }
    }
    var onChange: (() -> Void)?
    var schedule: Deadline.Schedule = Deadline.after
    private(set) var isOn = false
    private var stopTimer: (() -> Void)?
    /// Pairing turned this on, so pairing turns it off.
    private var heldForPairing = false

    func toggle() {
        set(!isOn)
    }

    /// On restarts the 10 minutes, and a timer from an earlier period can no longer fire.
    func set(_ on: Bool) {
        stopTimer?()
        stopTimer = nil
        heldForPairing = false
        isOn = on
        core?.setVisible(on)
        if on {
            stopTimer = schedule(Self.lifetime) { [weak self] in self?.set(false) }
        }
        onChange?()
    }

    /// The side that types a code finds this device only through its record, and a person who
    /// asks to add a device expects it to be found, so the code on show brings this on.
    func holdForPairing() {
        guard !isOn else { return }
        set(true)
        heldForPairing = true
    }

    /// Leaves on what a person turned on.
    func releaseFromPairing() {
        if heldForPairing {
            set(false)
        }
    }
}
