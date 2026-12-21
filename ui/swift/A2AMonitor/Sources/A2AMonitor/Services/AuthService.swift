import AuthenticationServices
import Combine
import CryptoKit
import Foundation
import os
import Security
#if canImport(UIKit)
import UIKit
#elseif canImport(AppKit)
import AppKit
#endif

/// Authentication service for zero-trust Keycloak OIDC (PKCE) and legacy server auth.
/// Manages user sessions, coalesced token refresh, hardened Keychain storage, and cross-device sync.
@MainActor
class AuthService: NSObject, ObservableObject {
    // MARK: - Published State

    @Published var isAuthenticated = false
    @Published var isLoading = false
    @Published var isGuestMode = false
    @Published var currentUser: UserSession?
    @Published var syncState: SyncState?
    @Published var error: String?

    // Token state
    @Published private(set) var accessToken: String?
    @Published private(set) var refreshToken: String?
    @Published private(set) var tokenExpiresAt: Date?

    // MARK: - OIDC Configuration (Quantum Forge Keycloak)

    private static let keycloakBaseURL = "\(ServerEndpoint.keycloakIssuerURL)/protocol/openid-connect"
    private static let oidcClientID = "codetether-ios"
    private static let oidcCallbackScheme = "run.codetether.ios"
    private static let oidcCallbackPath = "/auth/callback"
    private static let oidcRedirectURI = "run.codetether.ios:/auth/callback"
    private static let oidcScopes = "openid profile email offline_access"

    private static let logger = Logger(subsystem: "com.a2a.monitor", category: "auth")

    // MARK: - Private

    private var baseURL: URL
    private var session: URLSession
    private var refreshTask: Task<Void, Never>?
    private var inFlightRefresh: Task<Void, Error>?
    private var cancellables = Set<AnyCancellable>()
    private var activeWebAuthSession: ASWebAuthenticationSession?
    private var authMode: String = "server" // "oidc" or "server"

    // Keychain keys
    private let accessTokenKey = "a2a_access_token"
    private let refreshTokenKey = "a2a_refresh_token"
    private let userIdKey = "a2a_user_id"
    private let sessionIdKey = "a2a_session_id"
    private let authModeKey = "a2a_auth_mode"
    private let cachedUserKey = "a2a_cached_user_json"

    // MARK: - Device Info

    private var deviceId: String {
        #if os(iOS)
        return UIDevice.current.identifierForVendor?.uuidString ?? UUID().uuidString
        #elseif os(macOS)
        return getMacDeviceId()
        #else
        return UUID().uuidString
        #endif
    }

    private var deviceName: String {
        #if os(iOS)
        return UIDevice.current.name
        #elseif os(macOS)
        return Host.current().localizedName ?? "Mac"
        #else
        return "Unknown Device"
        #endif
    }

    private var deviceType: String {
        #if os(iOS)
        return UIDevice.current.userInterfaceIdiom == .pad ? "ipad" : "ios"
        #elseif os(macOS)
        return "macos"
        #elseif os(tvOS)
        return "tvos"
        #elseif os(watchOS)
        return "watchos"
        #else
        return "unknown"
        #endif
    }

    #if os(macOS)
    private func getMacDeviceId() -> String {
        let platformExpert = IOServiceGetMatchingService(
            kIOMainPortDefault,
            IOServiceMatching("IOPlatformExpertDevice")
        )

        if platformExpert != 0 {
            if let serialNumberAsCFString = IORegistryEntryCreateCFProperty(
                platformExpert,
                kIOPlatformUUIDKey as CFString,
                kCFAllocatorDefault,
                0
            ) {
                IOObjectRelease(platformExpert)
                return serialNumberAsCFString.takeUnretainedValue() as? String ?? UUID().uuidString
            }
            IOObjectRelease(platformExpert)
        }
        return UUID().uuidString
    }
    #endif

    // MARK: - Init

    init(baseURL: String = ServerEndpoint.recommended.url) {
        self.baseURL = URL(string: baseURL) ?? URL(string: ServerEndpoint.recommended.url)!

        let config = URLSessionConfiguration.ephemeral
        config.urlCache = nil
        config.httpCookieStorage = nil
        config.requestCachePolicy = .reloadIgnoringLocalCacheData
        config.timeoutIntervalForRequest = 30
        self.session = URLSession(configuration: config)

        super.init()

        Task {
            await restoreSession()
        }
    }

    func updateBaseURL(_ url: String) {
        if let newURL = URL(string: url), let scheme = newURL.scheme?.lowercased(), scheme == "https" || scheme == "http" {
            baseURL = newURL
        }
    }

    // MARK: - Zero-Trust Keycloak OIDC Sign-In (PKCE S256)

    func signInWithKeycloak() async throws {
        isLoading = true
        error = nil
        defer { isLoading = false }

        let codeVerifier = Self.randomBase64URL(byteCount: 32)
        let codeChallenge = Self.base64URL(Data(SHA256.hash(data: Data(codeVerifier.utf8))))
        let state = Self.randomBase64URL(byteCount: 24)
        let nonce = Self.randomBase64URL(byteCount: 24)

        guard var components = URLComponents(string: "\(Self.keycloakBaseURL)/auth") else {
            throw AuthError.serverError("Invalid Keycloak authorization endpoint")
        }
        components.queryItems = [
            URLQueryItem(name: "client_id", value: Self.oidcClientID),
            URLQueryItem(name: "response_type", value: "code"),
            URLQueryItem(name: "redirect_uri", value: Self.oidcRedirectURI),
            URLQueryItem(name: "scope", value: Self.oidcScopes),
            URLQueryItem(name: "state", value: state),
            URLQueryItem(name: "nonce", value: nonce),
            URLQueryItem(name: "code_challenge", value: codeChallenge),
            URLQueryItem(name: "code_challenge_method", value: "S256")
        ]
        guard let authURL = components.url else {
            throw AuthError.serverError("Could not build Keycloak sign-in URL")
        }

        let callbackURL = try await runWebAuthSession(url: authURL)
        guard let cbComponents = URLComponents(url: callbackURL, resolvingAgainstBaseURL: false),
              cbComponents.scheme?.lowercased() == Self.oidcCallbackScheme,
              cbComponents.path == Self.oidcCallbackPath else {
            throw AuthError.serverError("Unexpected authentication callback")
        }

        let items = Dictionary(uniqueKeysWithValues: (cbComponents.queryItems ?? []).compactMap { item in
            item.value.map { (item.name, $0) }
        })
        if let err = items["error"] {
            let desc = items["error_description"] ?? err
            throw AuthError.serverError("Keycloak sign-in failed: \(desc)")
        }
        guard items["state"] == state, let code = items["code"], !code.isEmpty else {
            throw AuthError.serverError("Authentication state mismatch")
        }

        try await exchangeOIDCToken(params: [
            "grant_type": "authorization_code",
            "client_id": Self.oidcClientID,
            "code": code,
            "redirect_uri": Self.oidcRedirectURI,
            "code_verifier": codeVerifier
        ])

        authMode = "oidc"
        saveToKeychain()
        isAuthenticated = true
        scheduleTokenRefresh()
        await loadSyncState()
    }

    func cancelWebAuthSession() {
        activeWebAuthSession?.cancel()
        activeWebAuthSession = nil
        isLoading = false
    }

    private func exchangeOIDCToken(params: [String: String], dpopNonce: String? = nil) async throws {
        guard let tokenURL = URL(string: "\(Self.keycloakBaseURL)/token") else {
            throw AuthError.serverError("Invalid Keycloak token endpoint")
        }
        var request = URLRequest(url: tokenURL)
        request.httpMethod = "POST"
        request.setValue("application/x-www-form-urlencoded", forHTTPHeaderField: "Content-Type")
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        let dpopProof = try DPoPKeyPair.makeProof(method: "POST", url: tokenURL, nonce: dpopNonce)
        request.setValue(dpopProof, forHTTPHeaderField: "DPoP")
        let encoded = params.map { key, value in
            "\(Self.formEscape(key))=\(Self.formEscape(value))"
        }.joined(separator: "&")
        request.httpBody = Data(encoded.utf8)

        let (data, response) = try await session.data(for: request)
        guard let http = response as? HTTPURLResponse else {
            throw AuthError.invalidResponse
        }
        // Handle RFC 9449 DPoP-Nonce challenge once.
        if http.statusCode == 400, dpopNonce == nil,
           let nextNonce = http.value(forHTTPHeaderField: "DPoP-Nonce"), !nextNonce.isEmpty {
            try await exchangeOIDCToken(params: params, dpopNonce: nextNonce)
            return
        }
        if http.statusCode == 400 || http.statusCode == 401 {
            if let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let err = obj["error"] as? String {
                if err == "invalid_grant" {
                    throw AuthError.sessionExpired
                }
                let desc = (obj["error_description"] as? String) ?? err
                throw AuthError.serverError("Keycloak rejected sign-in (HTTP \(http.statusCode)): \(desc)")
            }
            throw AuthError.serverError("Keycloak rejected credentials (HTTP \(http.statusCode))")
        }
        guard (200...299).contains(http.statusCode) else {
            throw AuthError.serverError("Keycloak token exchange failed (HTTP \(http.statusCode))")
        }

        struct OIDCTokenResponse: Decodable {
            let access_token: String
            let refresh_token: String?
            let expires_in: Int?
        }

        let decoded = try JSONDecoder().decode(OIDCTokenResponse.self, from: data)
        accessToken = decoded.access_token
        if let newRefresh = decoded.refresh_token, !newRefresh.isEmpty {
            refreshToken = newRefresh
        }
        let ttl = max(60, decoded.expires_in ?? 300)
        tokenExpiresAt = Date().addingTimeInterval(TimeInterval(ttl))
        currentUser = Self.userSessionFromJWT(decoded.access_token) ?? currentUser
    }

    private func runWebAuthSession(url: URL) async throws -> URL {
        // Cancel any lingering session before starting a fresh one so sign-in never gets stuck.
        activeWebAuthSession?.cancel()
        activeWebAuthSession = nil

        return try await withCheckedThrowingContinuation { continuation in
            var resumed = false
            let finish: (Result<URL, Error>) -> Void = { result in
                guard !resumed else { return }
                resumed = true
                continuation.resume(with: result)
            }
            let handle: (URL?, Error?) -> Void = { [weak self] callbackURL, error in
                Task { @MainActor in
                    self?.activeWebAuthSession = nil
                    if let error {
                        finish(.failure(error))
                    } else if let callbackURL {
                        finish(.success(callbackURL))
                    } else {
                        finish(.failure(AuthError.invalidResponse))
                    }
                }
            }
            let webSession: ASWebAuthenticationSession
            if #available(iOS 17.4, macOS 14.4, *) {
                webSession = ASWebAuthenticationSession(
                    url: url,
                    callback: .customScheme(Self.oidcCallbackScheme),
                    completionHandler: handle
                )
            } else {
                webSession = ASWebAuthenticationSession(
                    url: url,
                    callbackURLScheme: Self.oidcCallbackScheme,
                    completionHandler: handle
                )
            }
            webSession.presentationContextProvider = self
            webSession.prefersEphemeralWebBrowserSession = false
            self.activeWebAuthSession = webSession
            if !webSession.start() {
                self.activeWebAuthSession = nil
                finish(.failure(AuthError.serverError("Unable to start browser sign-in session")))
            }
        }
    }

    // MARK: - Legacy Email/Password Login (Fallback & UI Tests)

    /// Login with username and password against /v1/auth/login
    func login(username: String, password: String) async throws {
        isLoading = true
        error = nil

        defer { isLoading = false }

        let url = baseURL.appendingPathComponent("v1/auth/login")
        var request = URLRequest(url: url)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")

        let body: [String: Any] = [
            "username": username,
            "password": password,
            "device_id": deviceId,
            "device_name": deviceName,
            "device_type": deviceType
        ]
        request.httpBody = try JSONSerialization.data(withJSONObject: body)

        let (data, response) = try await session.data(for: request)

        guard let httpResponse = response as? HTTPURLResponse else {
            throw AuthError.invalidResponse
        }

        guard httpResponse.statusCode == 200 else {
            throw AuthError.serverError(LoginFailure.message(status: httpResponse.statusCode, data: data))
        }

        let loginResponse = try JSONDecoder().decode(LoginResponse.self, from: data)

        accessToken = loginResponse.accessToken
        refreshToken = loginResponse.refreshToken
        currentUser = loginResponse.session
        tokenExpiresAt = Self.parseISO8601Date(loginResponse.expiresAt)
        authMode = "server"

        saveToKeychain()
        isAuthenticated = true
        scheduleTokenRefresh()
        await loadSyncState()
    }

    /// Refresh the access token, coalescing concurrent callers.
    func refreshAccessToken() async throws {
        if let existing = inFlightRefresh {
            return try await existing.value
        }

        let task = Task<Void, Error> { @MainActor in
            defer { self.inFlightRefresh = nil }
            try await self.performTokenRefresh()
        }
        inFlightRefresh = task
        return try await task.value
    }

    private func performTokenRefresh() async throws {
        guard let refresh = refreshToken, !refresh.isEmpty else {
            throw AuthError.noRefreshToken
        }

        if authMode == "oidc" {
            do {
                try await exchangeOIDCToken(params: [
                    "grant_type": "refresh_token",
                    "client_id": Self.oidcClientID,
                    "refresh_token": refresh
                ])
                saveToKeychain()
                scheduleTokenRefresh()
                return
            } catch AuthError.sessionExpired {
                await logout()
                throw AuthError.sessionExpired
            }
        }

        let url = baseURL.appendingPathComponent("v1/auth/refresh")
        var request = URLRequest(url: url)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")

        let body = ["refresh_token": refresh]
        request.httpBody = try JSONEncoder().encode(body)

        let (data, response) = try await session.data(for: request)

        guard let httpResponse = response as? HTTPURLResponse else {
            throw AuthError.invalidResponse
        }

        if httpResponse.statusCode == 401 {
            await logout()
            throw AuthError.sessionExpired
        }

        guard httpResponse.statusCode == 200 else {
            throw AuthError.serverError("Token refresh failed (HTTP \(httpResponse.statusCode))")
        }

        let refreshResponse = try JSONDecoder().decode(RefreshResponse.self, from: data)

        accessToken = refreshResponse.accessToken
        refreshToken = refreshResponse.refreshToken
        currentUser = refreshResponse.session
        tokenExpiresAt = Self.parseISO8601Date(refreshResponse.expiresAt)

        saveToKeychain()
        scheduleTokenRefresh()
    }

    /// Logout and clear session
    func logout() async {
        if authMode == "server", let sessionId = currentUser?.sessionId {
            let url = baseURL.appendingPathComponent("v1/auth/logout")
            var request = URLRequest(url: url)
            request.httpMethod = "POST"
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")

            if let token = accessToken {
                request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
            }

            let body = ["session_id": sessionId]
            request.httpBody = try? JSONEncoder().encode(body)
            _ = try? await session.data(for: request)
        } else if authMode == "oidc", let refresh = refreshToken,
                  let revokeURL = URL(string: "\(Self.keycloakBaseURL)/logout") {
            var request = URLRequest(url: revokeURL)
            request.httpMethod = "POST"
            request.setValue("application/x-www-form-urlencoded", forHTTPHeaderField: "Content-Type")
            if let proof = try? DPoPKeyPair.makeProof(method: "POST", url: revokeURL) {
                request.setValue(proof, forHTTPHeaderField: "DPoP")
            }
            let form = "client_id=\(Self.formEscape(Self.oidcClientID))&refresh_token=\(Self.formEscape(refresh))"
            request.httpBody = Data(form.utf8)
            _ = try? await session.data(for: request)
        }

        accessToken = nil
        refreshToken = nil
        currentUser = nil
        syncState = nil
        tokenExpiresAt = nil
        isAuthenticated = false
        isGuestMode = false
        authMode = "server"

        clearKeychain()

        refreshTask?.cancel()
        refreshTask = nil
        inFlightRefresh?.cancel()
        inFlightRefresh = nil
    }

    // MARK: - Guest Mode

    func enableGuestMode() {
        isGuestMode = true
        isAuthenticated = true
        currentUser = nil
        syncState = nil
    }

    func disableGuestMode() {
        isGuestMode = false
        isAuthenticated = false
    }

    // MARK: - Sync State

    func loadSyncState() async {
        guard let userId = currentUser?.userId else { return }

        let url = baseURL.appendingPathComponent("v1/auth/sync")
        guard var components = URLComponents(url: url, resolvingAgainstBaseURL: false) else { return }
        components.queryItems = [URLQueryItem(name: "user_id", value: userId)]
        guard let requestURL = components.url else { return }

        var request = URLRequest(url: requestURL)
        if let token = accessToken {
            request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }

        do {
            let (data, response) = try await session.data(for: request)
            if let httpResponse = response as? HTTPURLResponse {
                guard (200...299).contains(httpResponse.statusCode) else {
                    Self.logger.warning("Sync state request failed with status \(httpResponse.statusCode)")
                    return
                }
            }
            syncState = try JSONDecoder().decode(SyncState.self, from: data)
        } catch {
            Self.logger.warning("Failed to load sync state: \(error.localizedDescription, privacy: .public)")
        }
    }

    func getUserCodebases() async throws -> [UserCodebaseAssociation] {
        guard let userId = currentUser?.userId else {
            throw AuthError.notAuthenticated
        }

        let url = baseURL.appendingPathComponent("v1/auth/user/\(userId)/workspaces")
        var request = URLRequest(url: url)
        if let token = accessToken {
            request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }

        let (data, response) = try await session.data(for: request)
        guard let http = response as? HTTPURLResponse, (200...299).contains(http.statusCode) else {
            throw AuthError.serverError("Failed to fetch user workspaces")
        }
        return try JSONDecoder().decode([UserCodebaseAssociation].self, from: data)
    }

    func associateCodebase(codebaseId: String, role: String = "owner") async throws {
        guard let userId = currentUser?.userId else {
            throw AuthError.notAuthenticated
        }

        let url = baseURL.appendingPathComponent("v1/auth/user/\(userId)/workspaces")
        var request = URLRequest(url: url)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        if let token = accessToken {
            request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }

        let body = ["workspace_id": codebaseId, "role": role]
        request.httpBody = try JSONEncoder().encode(body)

        let (_, response) = try await session.data(for: request)
        guard let httpResponse = response as? HTTPURLResponse, (200...299).contains(httpResponse.statusCode) else {
            throw AuthError.serverError("Failed to associate codebase")
        }

        await loadSyncState()
    }

    func createAgentSession(codebaseId: String, agentType: String = "build") async throws -> UserAgentSession {
        guard let userId = currentUser?.userId else {
            throw AuthError.notAuthenticated
        }

        guard var components = URLComponents(url: baseURL.appendingPathComponent("v1/auth/user/\(userId)/agent-sessions"), resolvingAgainstBaseURL: false) else {
            throw AuthError.invalidResponse
        }
        components.queryItems = [
            URLQueryItem(name: "workspace_id", value: codebaseId),
            URLQueryItem(name: "agent_type", value: agentType),
            URLQueryItem(name: "device_id", value: deviceId)
        ]
        guard let requestURL = components.url else { throw AuthError.invalidResponse }

        var request = URLRequest(url: requestURL)
        request.httpMethod = "POST"
        if let token = accessToken {
            request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }

        let (data, response) = try await session.data(for: request)
        guard let http = response as? HTTPURLResponse, (200...299).contains(http.statusCode) else {
            throw AuthError.serverError("Failed to create agent session")
        }

        struct Response: Codable {
            let success: Bool
            let session: UserAgentSession
        }

        let decoded = try JSONDecoder().decode(Response.self, from: data)
        await loadSyncState()
        return decoded.session
    }

    func getUserAgentSessions() async throws -> [UserAgentSession] {
        guard let userId = currentUser?.userId else {
            throw AuthError.notAuthenticated
        }

        let url = baseURL.appendingPathComponent("v1/auth/user/\(userId)/agent-sessions")
        var request = URLRequest(url: url)
        if let token = accessToken {
            request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }

        let (data, response) = try await session.data(for: request)
        guard let http = response as? HTTPURLResponse, (200...299).contains(http.statusCode) else {
            throw AuthError.serverError("Failed to load user agent sessions")
        }
        return try JSONDecoder().decode([UserAgentSession].self, from: data)
    }

    // MARK: - Auth Status

    func checkAuthStatus() async -> AuthStatusResponse? {
        let url = baseURL.appendingPathComponent("v1/auth/status")

        do {
            let (data, _) = try await session.data(from: url)
            return try JSONDecoder().decode(AuthStatusResponse.self, from: data)
        } catch {
            Self.logger.warning("Failed to check auth status: \(error.localizedDescription, privacy: .public)")
            return nil
        }
    }

    // MARK: - Token Management

    var authorizationHeader: String? {
        guard let token = accessToken else { return nil }
        return "Bearer \(token)"
    }

    var needsRefresh: Bool {
        guard let expires = tokenExpiresAt else {
            return accessToken != nil
        }
        return Date().addingTimeInterval(60) >= expires
    }

    /// Called when the app returns to foreground so expired tokens refresh cleanly without wiping offline sessions.
    func refreshIfNeededOnForeground() async {
        guard isAuthenticated, !isGuestMode, needsRefresh else { return }
        do {
            try await refreshAccessToken()
        } catch AuthError.sessionExpired {
            Self.logger.notice("Foreground refresh detected expired session")
        } catch {
            Self.logger.warning("Foreground token refresh deferred (transient error): \(error.localizedDescription, privacy: .public)")
        }
    }

    private func scheduleTokenRefresh() {
        refreshTask?.cancel()
        guard let expires = tokenExpiresAt else { return }

        let refreshTime = expires.addingTimeInterval(-60)
        let delay = max(5, refreshTime.timeIntervalSinceNow)

        refreshTask = Task {
            try? await Task.sleep(nanoseconds: UInt64(delay * 1_000_000_000))
            guard !Task.isCancelled else { return }

            var retryCount = 0
            let maxRetries = 3

            while retryCount < maxRetries {
                do {
                    try await refreshAccessToken()
                    return
                } catch AuthError.sessionExpired {
                    return
                } catch {
                    retryCount += 1
                    Self.logger.warning("Scheduled token refresh attempt \(retryCount) failed: \(error.localizedDescription, privacy: .public)")
                    if retryCount < maxRetries {
                        let backoffDelay = pow(2.0, Double(retryCount))
                        try? await Task.sleep(nanoseconds: UInt64(backoffDelay * 1_000_000_000))
                    }
                }
            }
            // Do NOT log out on transient network errors — keep Keychain intact for foreground retry.
            Self.logger.warning("Token refresh paused after transient failures; will retry on foreground")
        }
    }

    // MARK: - Keychain

    private func saveToKeychain() {
        if let access = accessToken {
            KeychainHelper.save(key: accessTokenKey, value: access)
        }
        if let refresh = refreshToken {
            KeychainHelper.save(key: refreshTokenKey, value: refresh)
        }
        if let userId = currentUser?.userId {
            KeychainHelper.save(key: userIdKey, value: userId)
        }
        if let sessionId = currentUser?.sessionId {
            KeychainHelper.save(key: sessionIdKey, value: sessionId)
        }
        KeychainHelper.save(key: authModeKey, value: authMode)
        if let user = currentUser, let data = try? JSONEncoder().encode(user),
           let json = String(data: data, encoding: .utf8) {
            KeychainHelper.save(key: cachedUserKey, value: json)
        }
    }

    private func clearKeychain() {
        KeychainHelper.delete(key: accessTokenKey)
        KeychainHelper.delete(key: refreshTokenKey)
        KeychainHelper.delete(key: userIdKey)
        KeychainHelper.delete(key: sessionIdKey)
        KeychainHelper.delete(key: authModeKey)
        KeychainHelper.delete(key: cachedUserKey)
    }

    private func restoreSession() async {
        guard let access = KeychainHelper.load(key: accessTokenKey),
              let refresh = KeychainHelper.load(key: refreshTokenKey) else {
            return
        }

        accessToken = access
        refreshToken = refresh
        authMode = KeychainHelper.load(key: authModeKey) ?? "server"

        if let cachedJSON = KeychainHelper.load(key: cachedUserKey),
           let data = cachedJSON.data(using: .utf8),
           let user = try? JSONDecoder().decode(UserSession.self, from: data) {
            currentUser = user
        } else if authMode == "oidc" {
            currentUser = Self.userSessionFromJWT(access)
        }

        // Optimistically restore authenticated state so offline launches stay usable
        isAuthenticated = true

        var retryCount = 0
        let maxRetries = 3

        while retryCount < maxRetries {
            do {
                try await refreshAccessToken()
                await loadSyncState()
                return
            } catch AuthError.sessionExpired {
                // Only clear Keychain when the auth server explicitly rejects the refresh token
                return
            } catch {
                retryCount += 1
                Self.logger.warning("Session restore refresh attempt \(retryCount) failed: \(error.localizedDescription, privacy: .public)")
                if retryCount < maxRetries {
                    let backoffDelay = pow(2.0, Double(retryCount))
                    try? await Task.sleep(nanoseconds: UInt64(backoffDelay * 1_000_000_000))
                }
            }
        }

        // Keep session intact if offline — foreground refresh will re-validate once connectivity returns.
        Self.logger.notice("Session restore kept cached credentials after transient network errors")
    }

    // MARK: - Helpers

    private static func parseISO8601Date(_ value: String) -> Date? {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        if let date = formatter.date(from: value) { return date }
        formatter.formatOptions = [.withInternetDateTime]
        return formatter.date(from: value)
    }

    private static func randomBase64URL(byteCount: Int) -> String {
        var bytes = [UInt8](repeating: 0, count: byteCount)
        _ = SecRandomCopyBytes(kSecRandomDefault, byteCount, &bytes)
        return base64URL(Data(bytes))
    }

    private static func base64URL(_ data: Data) -> String {
        data.base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }

    private static func formEscape(_ value: String) -> String {
        var allowed = CharacterSet.alphanumerics
        allowed.insert(charactersIn: "-._~")
        return value.addingPercentEncoding(withAllowedCharacters: allowed) ?? value
    }

    private static func userSessionFromJWT(_ jwt: String) -> UserSession? {
        let segments = jwt.split(separator: ".")
        guard segments.count >= 2 else { return nil }
        var base64 = String(segments[1])
            .replacingOccurrences(of: "-", with: "+")
            .replacingOccurrences(of: "_", with: "/")
        let remainder = base64.count % 4
        if remainder > 0 {
            base64 += String(repeating: "=", count: 4 - remainder)
        }
        guard let payloadData = Data(base64Encoded: base64),
              let claims = try? JSONSerialization.jsonObject(with: payloadData) as? [String: Any] else {
            return nil
        }

        let sub = (claims["sub"] as? String) ?? (claims["sid"] as? String) ?? "oidc-user"
        let email = (claims["email"] as? String) ?? (claims["preferred_username"] as? String) ?? "\(sub)@quantum-forge.io"
        let username = (claims["preferred_username"] as? String) ?? email
        let name = (claims["name"] as? String) ?? username
        let sid = (claims["sid"] as? String) ?? UUID().uuidString
        let realmRoles = ((claims["realm_access"] as? [String: Any])?["roles"] as? [String]) ?? []

        let json: [String: Any] = [
            "user_id": sub,
            "email": email,
            "username": username,
            "name": name,
            "session_id": sid,
            "roles": realmRoles
        ]
        guard let encoded = try? JSONSerialization.data(withJSONObject: json) else { return nil }
        return try? JSONDecoder().decode(UserSession.self, from: encoded)
    }
}

// MARK: - ASWebAuthenticationPresentationContextProviding

extension AuthService: ASWebAuthenticationPresentationContextProviding {
    nonisolated func presentationAnchor(for session: ASWebAuthenticationSession) -> ASPresentationAnchor {
        #if os(iOS)
        return MainActor.assumeIsolated {
            UIApplication.shared.connectedScenes
                .compactMap { $0 as? UIWindowScene }
                .flatMap(\.windows)
                .first { $0.isKeyWindow } ?? ASPresentationAnchor()
        }
        #else
        return MainActor.assumeIsolated {
            NSApplication.shared.windows.first ?? ASPresentationAnchor()
        }
        #endif
    }
}

// MARK: - Auth Errors

enum AuthError: LocalizedError {
    case invalidCredentials
    case invalidResponse
    case serverError(String)
    case noRefreshToken
    case sessionExpired
    case notAuthenticated

    var errorDescription: String? {
        switch self {
        case .invalidCredentials:
            return "Invalid username or password"
        case .invalidResponse:
            return "Invalid server response"
        case .serverError(let message):
            return message
        case .noRefreshToken:
            return "No refresh token available"
        case .sessionExpired:
            return "Session expired. Please sign in again."
        case .notAuthenticated:
            return "Not authenticated"
        }
    }
}

// MARK: - Hardened Keychain Helper

struct KeychainHelper {
    private static let service = "com.a2a.monitor.auth"
    private static let logger = Logger(subsystem: "com.a2a.monitor", category: "keychain")

    @discardableResult
    static func save(key: String, value: String) -> Bool {
        guard let data = value.data(using: .utf8) else {
            logger.error("Keychain encode failed for key \(key, privacy: .public)")
            return false
        }

        // Delete any existing item (both new namespaced and legacy un-namespaced entries)
        delete(key: key)

        let addQuery: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: key,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
            kSecValueData as String: data
        ]

        let addStatus = SecItemAdd(addQuery as CFDictionary, nil)
        if addStatus != errSecSuccess {
            logger.error("Keychain save failed for key \(key, privacy: .public): OSStatus \(addStatus)")
            return false
        }
        return true
    }

    static func load(key: String) -> String? {
        let namespacedQuery: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: key,
            kSecReturnData as String: true,
            kSecMatchLimit as String: kSecMatchLimitOne
        ]
        if let found = copyString(matching: namespacedQuery) {
            return found
        }

        // One-time migration fallback for legacy entries saved without kSecAttrService
        let legacyQuery: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrAccount as String: key,
            kSecReturnData as String: true,
            kSecMatchLimit as String: kSecMatchLimitOne
        ]
        if let legacy = copyString(matching: legacyQuery) {
            save(key: key, value: legacy)
            return legacy
        }
        return nil
    }

    private static func copyString(matching query: [String: Any]) -> String? {
        var result: AnyObject?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        guard status == errSecSuccess,
              let data = result as? Data,
              let value = String(data: data, encoding: .utf8) else {
            return nil
        }
        return value
    }

    @discardableResult
    static func delete(key: String) -> Bool {
        let namespacedQuery: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: key
        ]
        let status1 = SecItemDelete(namespacedQuery as CFDictionary)

        let legacyQuery: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrAccount as String: key
        ]
        let status2 = SecItemDelete(legacyQuery as CFDictionary)

        return (status1 == errSecSuccess || status1 == errSecItemNotFound)
            && (status2 == errSecSuccess || status2 == errSecItemNotFound)
    }
}
