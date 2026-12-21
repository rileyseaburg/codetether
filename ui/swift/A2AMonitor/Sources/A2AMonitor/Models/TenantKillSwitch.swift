import Foundation

/// Durable tenant session kill-switch state from `/v1/tenants/me/kill-switch`.
struct TenantKillSwitchState: Codable, Equatable {
    let tenantId: String
    let enabled: Bool
    let activeSessions: Int?
    let pendingCancellations: Int
    let sessionsChanged: Int?

    enum CodingKeys: String, CodingKey {
        case tenantId = "tenant_id"
        case enabled
        case activeSessions = "active_sessions"
        case pendingCancellations = "pending_cancellations"
        case sessionsChanged = "sessions_changed"
    }

    var isValid: Bool {
        !tenantId.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && pendingCancellations >= 0
    }

    var statusSummary: String {
        var parts: [String] = [
            tenantId,
            enabled ? "New sessions blocked" : "New sessions allowed"
        ]
        if let active = activeSessions, active >= 0 {
            parts.append("\(active) active session\(active == 1 ? "" : "s")")
        } else {
            parts.append("Active session count unavailable")
        }
        if enabled, let changed = sessionsChanged {
            parts.append("\(changed) marked stopped")
        }
        parts.append("\(pendingCancellations) pending cancellation\(pendingCancellations == 1 ? "" : "s")")
        return parts.joined(separator: " · ")
    }
}

enum TenantKillSwitchError: LocalizedError, Equatable {
    case httpStatus(Int, isMutation: Bool)
    case invalidPayload(isMutation: Bool)
    case transport(isMutation: Bool)

    var errorDescription: String? {
        switch self {
        case .httpStatus(let code, let isMutation):
            let reason: String
            switch code {
            case 404:
                reason = "The API is missing the session control endpoint."
            case 403:
                reason = "Tenant administrator permission is required."
            case 401:
                reason = "Sign in again to manage sessions."
            default:
                reason = isMutation
                    ? "Change unconfirmed. Check status before trying again."
                    : "Session controls are unavailable."
            }
            return "\(reason) (HTTP \(code))"
        case .invalidPayload(let isMutation), .transport(let isMutation):
            return isMutation
                ? "Change unconfirmed. Check status before trying again."
                : "Could not load session controls."
        }
    }
}
