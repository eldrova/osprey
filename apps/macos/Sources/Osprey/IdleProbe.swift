import Foundation

/// `--idle-probe <seconds>`: the app as a `--data-dir` run starts it, left alone, and gone by
/// itself after `seconds`. `scripts/measure-macos.sh` reads its footprint and CPU time.
///
/// It differs from a real run only where a real run would raise a dialog or touch what the real
/// app owns: no notification permission request, an identity in memory instead of the Keychain,
/// no Finder service and no sweep of the real app's photo copies. It logs its pid, whether the
/// screen was locked and what discovery said, so a reading carries its conditions.
final class IdleProbe {
    private let seconds: Int
    private weak var directory: DeviceDirectory?

    init(seconds: Int) {
        self.seconds = seconds
    }

    /// Call at launch, before the core starts, so a core that never starts still ends the run.
    func start() {
        log("started pid \(ProcessInfo.processInfo.processIdentifier) locked=\(ScreenLock.isLocked)")
        let seconds = seconds
        DispatchQueue.main.asyncAfter(deadline: .now() + .seconds(seconds)) { [weak self] in
            MainActor.assumeIsolated { self?.finish() }
        }
        // `osprey_stop` can take 3 s, and this holds if the main thread ever hangs.
        Thread.detachNewThread {
            Foundation.sleep(UInt32(seconds + 6))
            _exit(2)
        }
    }

    /// Call before `directory.start()`, so the first discovery events are logged.
    func attach(_ directory: DeviceDirectory) {
        self.directory = directory
        log("core started")
        directory.onEvent = { [weak self] event in
            switch event {
            case .registered:
                self?.log("registered")
            case .failed(let what):
                self?.log("failed \(what)")
            case .browser(let state):
                self?.log("browser \(state)")
            // Peers are network data, and a reading needs only that one came, since its look-up
            // costs CPU time.
            case .peer(.added):
                self?.log("peer added")
            case .peer, .resolved, .named, .notNamed:
                break
            }
        }
    }

    private func finish() {
        directory?.stop()
        log("exit")
        exit(0)
    }

    private func log(_ text: String) {
        let time = String(format: "%.3f", Date().timeIntervalSince1970)
        FileHandle.standardOutput.write(Data("\(time) \(text)\n".utf8))
    }
}
