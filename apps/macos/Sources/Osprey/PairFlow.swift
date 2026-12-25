import Foundation

/// The part of the core pairing uses. `--self-test` and the tests put a stand-in here, because
/// neither may start the real core.
protocol PairCore: AnyObject {
    func showCode() -> String?
    func hideCode()
    /// Pairs with the device of that row, and returns the id its `paired` or `pair_failed`
    /// will carry. Nil when the device cannot be reached.
    func pair(code: String, with id: String) -> UInt64?
    func cancel(_ id: UInt64)
}

/// One pairing, on either side. This side either shows a code or types the code of a device it
/// chose. `docs/protocol.md` section 5.10 calls those the responder and the initiator.
final class PairFlow {
    enum Phase: Equatable {
        /// `nearby` in `PairModel` lists who could be typed for instead.
        case code(String)
        case entry(peer: PeerText, notice: String?)
        case pairing(peer: PeerText, code: String)
        case paired(peer: PeerText)
        case failed(reason: String)
    }

    /// `docs/protocol.md` section 5.10. The core sends nothing when a code runs out, or after
    /// the last of its attempts fails, so this counts them.
    static let codeLifetime: TimeInterval = 120
    static let attempts = 3
    static let codeLength = 6
    /// The failures that say the code on show is dead.
    private static let deadCode: Set<String> = ["code_expired", "code_invalidated"]

    weak var core: PairCore?
    var visible: VisibleMode?
    var onChange: (() -> Void)?
    var schedule: Deadline.Schedule = Deadline.after
    private(set) var phase: Phase?
    private var stopTimer: (() -> Void)?
    private var failedAttempts = 0
    /// The row chosen to type a code for.
    private var target: Device?
    private var running: UInt64?

    /// Add new device, and Try Again after a code that ran out.
    func begin() {
        phase = showCode()
        onChange?()
    }

    private func showCode() -> Phase {
        endCode()
        failedAttempts = 0
        guard let code = core?.showCode() else {
            return .failed(reason: UIString.failedInternal.text)
        }
        visible?.holdForPairing()
        stopTimer = schedule(Self.codeLifetime) { [weak self] in self?.codeDied("code_expired") }
        return .code(code)
    }

    /// Withdraws the code on show, if any.
    private func endCode() {
        guard case .code = phase else { return }
        stopTimer?()
        stopTimer = nil
        core?.hideCode()
        visible?.releaseFromPairing()
    }

    private func codeDied(_ reason: String) {
        endCode()
        phase = .failed(reason: Self.reasonText(reason))
        onChange?()
    }

    /// A press on a nearby device: this side types that device's code.
    func choose(_ device: Device) {
        endCode()
        target = device
        phase = .entry(peer: device.name, notice: nil)
        onChange?()
    }

    /// The sixth digit.
    func submit(_ code: String) {
        guard case .entry(let peer, _) = phase, let target else { return }
        guard let id = core?.pair(code: code, with: target.id) else {
            phase = .entry(peer: peer, notice: UIString.failedConnection.text)
            onChange?()
            return
        }
        running = id
        phase = .pairing(peer: peer, code: code)
        onChange?()
    }

    /// Cancel, Close, or the panel closing. A code must not stay usable with nothing on show.
    func cancel() {
        guard phase != nil else { return }
        endCode()
        if let running {
            core?.cancel(running)
        }
        running = nil
        target = nil
        phase = nil
        onChange?()
    }

    func handle(_ event: CoreEvent) {
        switch event {
        case .paired(let id, let device):
            guard id == running && id != nil || id == nil && isShowingCode else { return }
            if id == nil {
                // The core spent the code, so there is nothing left to hide.
                stopTimer?()
                stopTimer = nil
                visible?.releaseFromPairing()
            }
            running = nil
            phase = .paired(peer: device.shownName)
            onChange?()
        case .pairFailed(let id?, let reason) where id == running:
            running = nil
            guard case .pairing(let peer, _) = phase else { return }
            phase = .entry(peer: peer, notice: Self.reasonText(reason))
            onChange?()
        case .pairFailed(nil, let reason) where isShowingCode:
            // Any peer on the network can cause this, so a failure is no error of this person's.
            // It only spends one of the code's attempts.
            failedAttempts += 1
            if Self.deadCode.contains(reason) || failedAttempts >= Self.attempts {
                codeDied("code_invalidated")
            }
        default:
            break
        }
    }

    private var isShowingCode: Bool {
        if case .code = phase { return true }
        return false
    }

    /// A mistyped code fails key confirmation, and `invalid_code` means it was not six digits.
    /// Either way the person typed something wrong. The rest come from `failed.*`.
    static func reasonText(_ reason: String) -> String {
        let reasons: [String: UIString] = [
            "invalid_code": .pairFailedInvalidCode,
            "confirmation_failed": .pairFailedInvalidCode,
            "code_expired": .pairFailedCodeExpired,
            "code_invalidated": .pairFailedCodeInvalidated,
            "refused": .pairFailedRefused,
            "cancelled": .pairFailedCancelled,
        ]
        return reasons[reason]?.text ?? SendFlow.reasonText(reason)
    }
}
