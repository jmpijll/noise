import AppKit
import UserNotifications

/// Noise's own banners. Off until the user turns them on (W174).
@MainActor
final class NotificationController: NSObject, UNUserNotificationCenterDelegate {
    var opened: (_ origin: String, _ channelId: Int64) -> Void = { _, _ in }
    var sharingScreen: () -> Bool = { false }
    private let defaults: UserDefaults
    /// Nil outside an app bundle (tests), where the center would trap.
    private let center: UNUserNotificationCenter?
    private static let offeredKey = "noise.notifications.offered"
    private static let enabledKey = "noise.notifications.enabled"

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        center = Bundle.main.bundleURL.pathExtension == "app" ? .current() : nil
        super.init()
        center?.delegate = self
    }

    var isEnabled: Bool { defaults.bool(forKey: Self.enabledKey) }

    /// The state before this call. `offer` records that the offer was shown.
    func state(offer: Bool) -> [String: Any] {
        let state: [String: Any] = ["offered": defaults.bool(forKey: Self.offeredKey),
                                    "enabled": isEnabled]
        if offer { defaults.set(true, forKey: Self.offeredKey) }
        return state
    }

    func turnOff() {
        defaults.set(true, forKey: Self.offeredKey)
        defaults.set(false, forKey: Self.enabledKey)
    }

    func enable() async -> Bool {
        defaults.set(true, forKey: Self.offeredKey)
        let granted = (try? await center?.requestAuthorization(options: [.alert, .sound, .badge])) ?? false
        defaults.set(granted, forKey: Self.enabledKey)
        return granted
    }

    func post(_ note: NotificationRequest, origin: ServerOrigin, server: String) {
        guard let center, isEnabled,
              let text = NotificationPolicy.content(note, server: server, sharingScreen: sharingScreen()) else { return }
        let content = UNMutableNotificationContent()
        content.title = text.title
        content.body = text.body
        content.sound = note.silent == true ? nil : .default
        content.threadIdentifier = origin.key
        content.userInfo = ["origin": origin.key, "channelId": NSNumber(value: note.channelId), "kind": note.kind]
        center.add(UNNotificationRequest(identifier: UUID().uuidString, content: content, trigger: nil))
    }

    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification,
                                            withCompletionHandler done: @escaping (UNNotificationPresentationOptions) -> Void) {
        let kind = notification.request.content.userInfo["kind"] as? String ?? "other"
        DispatchQueue.main.async {
            // A screen share may have started since it was posted.
            let hide = NotificationPolicy.suppressed(kind: kind, sharingScreen: self.sharingScreen())
            done(hide ? [] : [.banner, .list, .sound])
        }
    }

    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse,
                                            withCompletionHandler done: @escaping () -> Void) {
        let info = response.notification.request.content.userInfo
        let origin = info["origin"] as? String
        let channel = (info["channelId"] as? NSNumber)?.int64Value
        let clicked = response.actionIdentifier == UNNotificationDefaultActionIdentifier
        DispatchQueue.main.async {
            if clicked, let origin, let channel { self.opened(origin, channel) }
            done()
        }
    }
}
