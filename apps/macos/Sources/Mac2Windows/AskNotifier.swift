import Foundation
import UserNotifications

/// Shows an Ask outside the panel. `--self-test`, the tests and a probe never reach the real one:
/// `UNUserNotificationCenter` needs a bundle, and asking for permission raises a system dialog.
protocol AskNotifier: AnyObject {
    /// `accept` is true for Accept and false for Decline.
    var onAnswer: ((_ id: UInt64, _ accept: Bool) -> Void)? { get set }
    /// A person clicked the notification itself.
    var onOpen: (() -> Void)? { get set }
    func post(_ ask: IncomingModel)
    func remove(_ id: UInt64)
}

/// What a click on a notification means. Pure, because a `UNNotificationResponse` cannot be built
/// outside the system.
nonisolated enum AskResponse: Equatable {
    case answer(id: UInt64, accept: Bool)
    case open

    static let category = "ask"
    static let acceptAction = "accept"
    static let declineAction = "decline"
    private static let idKey = "id"
    private static let launchKey = "launch"

    /// The core numbers its transfers from 1 on each run, so a notification left by an earlier
    /// run could otherwise answer a different Ask.
    static func info(id: UInt64, launch: String) -> [String: String] {
        [idKey: String(id), launchKey: launch]
    }

    /// Nil for a notification of an earlier run, and for a dismissal.
    init?(action: String, info: [AnyHashable: Any], launch: String, defaultAction: String) {
        guard info[Self.launchKey] as? String == launch else { return nil }
        let id = (info[Self.idKey] as? String).flatMap(UInt64.init)
        switch (action, id) {
        case (Self.acceptAction, let id?): self = .answer(id: id, accept: true)
        case (Self.declineAction, let id?): self = .answer(id: id, accept: false)
        case (defaultAction, _): self = .open
        default: return nil
        }
    }
}

/// The delegate runs on a queue of the system's, and an isolated conformance there would trap,
/// so this one holds no state of the app and hands everything to main.
private nonisolated final class NotificationRelay: NSObject, UNUserNotificationCenterDelegate,
    @unchecked Sendable
{
    private let launch: String
    private let deliver: @Sendable (AskResponse) -> Void

    init(launch: String, deliver: @escaping @Sendable (AskResponse) -> Void) {
        self.launch = launch
        self.deliver = deliver
    }

    /// The app counts as frontmost whenever it has a panel up, and would otherwise show nothing.
    func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification,
        withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
    ) {
        completionHandler([.banner, .list, .sound])
    }

    func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        if let answer = AskResponse(
            action: response.actionIdentifier,
            info: response.notification.request.content.userInfo,
            launch: launch,
            defaultAction: UNNotificationDefaultActionIdentifier)
        {
            deliver(answer)
        }
        completionHandler()
    }
}

/// The notifications of one run of the app. Creating this asks for nothing: the dialog comes only
/// from `requestPermission`.
final class UserNotifier: AskNotifier {
    var onAnswer: ((UInt64, Bool) -> Void)?
    var onOpen: (() -> Void)?
    private let center = UNUserNotificationCenter.current()
    private let launch = UUID().uuidString
    private var relay: NotificationRelay?

    /// Nil where the system has no notifications for this process, as in a bare binary.
    static func make() -> UserNotifier? {
        Bundle.main.bundleIdentifier == nil ? nil : UserNotifier()
    }

    private init() {
        let relay = NotificationRelay(launch: launch) { [weak self] response in
            DispatchQueue.main.async {
                MainActor.assumeIsolated { self?.received(response) }
            }
        }
        self.relay = relay
        center.delegate = relay
        center.setNotificationCategories([Self.category])
        // An Ask of an earlier run is long gone, and its buttons would do nothing.
        center.removeAllDeliveredNotifications()
        center.removeAllPendingNotificationRequests()
    }

    /// Accept needs an unlocked Mac: a person passing a locked one must not take files onto it.
    static var category: UNNotificationCategory {
        UNNotificationCategory(
            identifier: AskResponse.category,
            actions: [
                UNNotificationAction(
                    identifier: AskResponse.declineAction,
                    title: UIString.incomingDecline.text,
                    options: []),
                UNNotificationAction(
                    identifier: AskResponse.acceptAction,
                    title: UIString.incomingAccept.text,
                    options: [.authenticationRequired]),
            ],
            intentIdentifiers: [])
    }

    func requestPermission() {
        center.requestAuthorization(options: [.alert, .sound]) { _, _ in }
    }

    /// The categories the system holds for this app, for `--self-test`.
    func registeredCategories(_ done: @escaping @Sendable (Set<String>) -> Void) {
        center.getNotificationCategories { categories in
            done(Set(categories.map(\.identifier)))
        }
    }

    static func content(for ask: IncomingModel, info: [String: String]) -> UNNotificationContent {
        let content = UNMutableNotificationContent()
        content.title = ask.sender.plain
        content.body = [UIString.incomingWantsToSend(summary: ask.summary), ask.warning]
            .compactMap { $0 }
            .joined(separator: "\n")
        content.subtitle = ask.sizeLine() ?? ""
        content.categoryIdentifier = AskResponse.category
        content.sound = .default
        content.userInfo = info
        return content
    }

    func post(_ ask: IncomingModel) {
        let request = UNNotificationRequest(
            identifier: Self.identifier(ask.id),
            content: Self.content(for: ask, info: AskResponse.info(id: ask.id, launch: launch)),
            trigger: nil)
        // With no permission this fails with nothing to show for it, and the panel still has
        // the Ask at the next opening.
        center.add(request) { _ in }
    }

    func remove(_ id: UInt64) {
        center.removePendingNotificationRequests(withIdentifiers: [Self.identifier(id)])
        center.removeDeliveredNotifications(withIdentifiers: [Self.identifier(id)])
    }

    private static func identifier(_ id: UInt64) -> String {
        "ask-\(id)"
    }

    private func received(_ response: AskResponse) {
        switch response {
        case .answer(let id, let accept): onAnswer?(id, accept)
        case .open: onOpen?()
        }
    }
}
