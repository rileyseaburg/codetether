import Foundation
import os

#if os(iOS)
import UIKit
import UserNotifications
#endif

/// Handles both APNs remote push registration and local user notifications for incoming agent updates.
final class NotificationService {
    static let shared = NotificationService()

    private static let logger = Logger(subsystem: "com.a2a.monitor", category: "notifications")
    private static let deviceTokenDefaultsKey = "apnsDeviceTokenHex"

    private init() {}

    /// Simple in-memory de-dupe so reconnects / refreshes don't spam notifications.
    private var recentlyNotifiedMessageIds: [String] = []
    private let maxRecentIds = 200

    /// Latest APNs device token (hex-encoded) received from UIApplicationDelegate.
    var deviceTokenHex: String? {
        get { UserDefaults.standard.string(forKey: Self.deviceTokenDefaultsKey) }
        set { UserDefaults.standard.set(newValue, forKey: Self.deviceTokenDefaultsKey) }
    }

    #if os(iOS)
    private let center = UNUserNotificationCenter.current()
    #endif

    // MARK: - Settings

    @MainActor
    var isEnabled: Bool {
        get { UserDefaults.standard.object(forKey: "notificationsEnabled") as? Bool ?? true }
        set { UserDefaults.standard.set(newValue, forKey: "notificationsEnabled") }
    }

    @MainActor
    var agentOnly: Bool {
        get { UserDefaults.standard.object(forKey: "notificationsAgentOnly") as? Bool ?? true }
        set { UserDefaults.standard.set(newValue, forKey: "notificationsAgentOnly") }
    }

    // MARK: - Lifecycle & APNs Registration

    func configure() {
        #if os(iOS)
        center.delegate = NotificationDelegate.shared
        #endif
    }

    func requestAuthorizationIfNeeded() async {
        #if os(iOS)
        let settings = await center.notificationSettings()
        switch settings.authorizationStatus {
        case .notDetermined:
            let granted = (try? await center.requestAuthorization(options: [.alert, .badge, .sound])) ?? false
            if granted {
                await MainActor.run {
                    UIApplication.shared.registerForRemoteNotifications()
                }
            }
        case .authorized, .provisional, .ephemeral:
            await MainActor.run {
                UIApplication.shared.registerForRemoteNotifications()
            }
        case .denied:
            break
        @unknown default:
            break
        }
        #endif
    }

    /// Stores the APNs device token from AppDelegate so authenticated clients can upload it.
    func updateDeviceToken(_ tokenData: Data) {
        let hex = tokenData.map { String(format: "%02x", $0) }.joined()
        deviceTokenHex = hex
        Self.logger.info("Registered APNs device token (\(hex.prefix(8), privacy: .public)…)")
        NotificationCenter.default.post(name: .apnsDeviceTokenUpdated, object: hex)
    }

    func didFailToRegisterForRemoteNotifications(_ error: Error) {
        Self.logger.warning("APNs registration failed: \(error.localizedDescription, privacy: .public)")
    }

    // MARK: - Local Notifications

    @MainActor
    func notifyIfNeeded(for message: Message) {
        guard isEnabled else { return }

        if agentOnly, message.type != .agent {
            return
        }

        let messageId = message.id
        if recentlyNotifiedMessageIds.contains(messageId) {
            return
        }

        recentlyNotifiedMessageIds.append(messageId)
        if recentlyNotifiedMessageIds.count > maxRecentIds {
            recentlyNotifiedMessageIds.removeFirst(recentlyNotifiedMessageIds.count - maxRecentIds)
        }

        #if os(iOS)
        scheduleLocalNotification(for: message)
        #endif
    }

    @MainActor
    func clearBadge() {
        #if os(iOS)
        Task {
            try? await center.setBadgeCount(0)
        }
        #endif
    }

    @MainActor
    func sendTestNotification() {
        #if os(iOS)
        let msg = Message(
            id: UUID().uuidString,
            timestamp: Date(),
            type: .agent,
            agentName: "A2A Agent",
            content: "Test alert: an agent message arrived."
        )
        scheduleLocalNotification(for: msg)
        #endif
    }

    #if os(iOS)
    private func scheduleLocalNotification(for message: Message) {
        let content = UNMutableNotificationContent()
        content.title = message.agentName.isEmpty ? "New agent message" : message.agentName

        let body = message.content.trimmingCharacters(in: .whitespacesAndNewlines)
        content.body = body.isEmpty ? "(No content)" : body
        content.sound = .default

        let request = UNNotificationRequest(
            identifier: "a2a.monitor.message.\(message.id)",
            content: content,
            trigger: nil
        )

        center.add(request) { _ in }
    }
    #endif
}

extension Notification.Name {
    static let apnsDeviceTokenUpdated = Notification.Name("com.a2a.monitor.apnsDeviceTokenUpdated")
}

#if os(iOS)
/// Presents notifications as banners even when the app is in the foreground.
final class NotificationDelegate: NSObject, UNUserNotificationCenterDelegate {
    static let shared = NotificationDelegate()

    private override init() {}

    func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        return [.banner, .sound, .badge]
    }

    func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse
    ) async {
        // Clear badge on notification tap
        try? await center.setBadgeCount(0)
    }
}
#endif
