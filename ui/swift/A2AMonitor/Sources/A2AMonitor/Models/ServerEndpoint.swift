import Foundation

/// Known server endpoints for A2A Monitor authentication and API access.
/// Surfaces the recommended server auth URL directly in the UI so users can
/// select a server without manually typing URLs.
struct ServerEndpoint: Identifiable, Equatable, Hashable {
    let id: String
    let name: String
    let url: String
    let subtitle: String
    let icon: String
    let isRecommended: Bool

    static let recommended = ServerEndpoint(
        id: "codetether",
        name: "CodeTether Cloud",
        url: "https://api.codetether.run",
        subtitle: "Recommended URL for server authentication",
        icon: "cloud.fill",
        isRecommended: true
    )

    static let keycloakIssuerURL = "https://auth.quantum-forge.io/realms/quantum-forge"

    static let presets: [ServerEndpoint] = [
        .recommended,
        ServerEndpoint(
            id: "local",
            name: "Local Server",
            url: "http://localhost:8000",
            subtitle: "Local A2A development server",
            icon: "laptopcomputer",
            isRecommended: false
        ),
        ServerEndpoint(
            id: "docker",
            name: "Docker Server",
            url: "http://localhost:9000",
            subtitle: "Local Docker container",
            icon: "shippingbox",
            isRecommended: false
        )
    ]

    /// Trims surrounding whitespace and trailing slashes from a server URL.
    static func normalizedURL(_ raw: String) -> String {
        var trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        while trimmed.hasSuffix("/") && trimmed != "http://" && trimmed != "https://" {
            trimmed.removeLast()
        }
        return trimmed
    }

    /// Returns the preset matching the given URL, if any.
    static func matchingPreset(for rawURL: String) -> ServerEndpoint? {
        let normalized = normalizedURL(rawURL).lowercased()
        guard !normalized.isEmpty else { return nil }
        return presets.first { normalizedURL($0.url).lowercased() == normalized }
    }

    /// Returns true when the given URL is non-empty and does not match a known preset.
    static func isCustomURL(_ rawURL: String) -> Bool {
        let normalized = normalizedURL(rawURL)
        return !normalized.isEmpty && matchingPreset(for: normalized) == nil
    }
}
