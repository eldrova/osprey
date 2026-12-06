import ServiceManagement

/// Whether the app starts at login, as the system has it.
enum LoginStart: Equatable {
    case off
    case on
    /// Registered, and a person turned it off or has yet to allow it in System Settings.
    case needsApproval
}

/// A press on the switch comes here. `--self-test` puts a stand-in in, since `set` changes what
/// the system starts.
protocol LoginItem: AnyObject {
    var state: LoginStart { get }
    /// False when the system refused.
    func set(_ on: Bool) -> Bool
}

final class SystemLoginItem: LoginItem {
    var state: LoginStart {
        switch SMAppService.mainApp.status {
        case .enabled: return .on
        case .requiresApproval: return .needsApproval
        default: return .off
        }
    }

    func set(_ on: Bool) -> Bool {
        do {
            if on {
                try SMAppService.mainApp.register()
            } else {
                try SMAppService.mainApp.unregister()
            }
            return true
        } catch {
            NSLog("Mac2Windows: the login item did not change: %@", "\(error)")
            return false
        }
    }
}
