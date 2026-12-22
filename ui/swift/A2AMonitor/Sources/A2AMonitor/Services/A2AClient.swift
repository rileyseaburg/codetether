import Foundation
import Combine

/// A2A Server API Client with SSE support and authentication.
///
/// Every request URL is built with `APIPath` (dynamic IDs percent-encoded as single segments,
/// no force-unwrapped components) and sent through `send`, which:
/// - attaches credentials through `AuthService.authorize` (Bearer, or DPoP + proof for bound tokens),
/// - never follows redirects (the session and streaming delegates refuse them),
/// - refreshes the token once and retries once on HTTP 401, rebuilding the request so the
///   original method, headers and body are preserved.
@MainActor
class A2AClient: ObservableObject {
    @Published var isConnected = false
    @Published var connectionError: String?

    private var baseURL: URL
    private var eventSourceTask: URLSessionDataTask?
    private var streamStartTask: Task<Void, Never>?
    private var session: URLSession
    private var cancellables = Set<AnyCancellable>()

    /// Shared JSON decoder configured for ISO 8601 dates from the server
    private let jsonDecoder: JSONDecoder = {
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .custom { decoder in
            let container = try decoder.singleValueContainer()
            let dateString = try container.decode(String.self)
            if let date = ServerDateParser.shared.date(from: dateString) {
                return date
            }
            throw DecodingError.dataCorruptedError(in: container, debugDescription: "Cannot decode date: \(dateString)")
        }
        return decoder
    }()

    // Auth service reference for adding authorization headers
    weak var authService: AuthService?

    var onMessage: ((Message) -> Void)?
    var onAgentStatus: ((Agent) -> Void)?
    var onStats: ((MonitorStats) -> Void)?
    var onError: ((Error) -> Void)?
    var onDisconnect: (() -> Void)?

    // Reconnection state
    private var reconnectAttempts = 0
    private let maxReconnectAttempts = 5
    private var reconnectTask: Task<Void, Never>?
    private var sseSession: URLSession?
    private var agentEventsSession: URLSession?
    /// Set when the monitor stream was refused with 401 so the next connect refreshes first.
    private var streamRequiresRefresh = false

    /// Reusable ISO8601 formatter for outgoing timestamps (avoids per-call allocation).
    private static let iso8601Output = ISO8601DateFormatter()
    private static let eventStreamAccept = "text/event-stream"

    /// - Parameters:
    ///   - baseURL: API base URL. Unsafe (non-loopback http) or malformed URLs resolve to the
    ///     recommended server instead.
    ///   - session: injected for mocked-local tests; defaults to an ephemeral session that never
    ///     follows redirects.
    init(baseURL: String = ServerEndpoint.recommended.url, session: URLSession? = nil) {
        self.baseURL = ServerEndpoint.validatedBaseURL(baseURL) ?? ServerEndpoint.recommendedBaseURL
        self.session = session ?? NetworkSession.make()
    }

    /// Unsafe or malformed URLs are ignored so the previously configured server stays selected.
    func updateBaseURL(_ url: String) {
        if let newURL = ServerEndpoint.validatedBaseURL(url) {
            baseURL = newURL
        }
    }

    // MARK: - Request Plumbing

    private func checkHTTPResponse(_ response: URLResponse, data: Data? = nil) throws {
        guard let http = response as? HTTPURLResponse else {
            throw A2AError.invalidResponse
        }
        guard (200..<300).contains(http.statusCode) else {
            if http.statusCode == 409, let data,
               let text = String(data: data, encoding: .utf8)?.lowercased(),
               text.contains("sessions_stopped") || text.contains("kill_switch") || text.contains("kill-switch") {
                throw A2AError.sessionsStopped
            }
            throw A2AError.httpFailure(http.statusCode)
        }
    }

    /// Unauthenticated GET request for a path; throws instead of crashing on a malformed base URL.
    private func request(_ path: APIPath, query: [URLQueryItem] = []) throws -> URLRequest {
        URLRequest(url: try path.url(base: baseURL, query: query))
    }

    /// Attaches credentials when an authenticated, non-guest session exists.
    /// Returns false when the request goes out without credentials (guest mode, signed out, tests).
    @discardableResult
    private func authorize(_ request: inout URLRequest, forceRefresh: Bool = false) async throws -> Bool {
        guard let authService, authService.isAuthenticated, !authService.isGuestMode else { return false }
        if forceRefresh {
            // A rejected token is refreshed best-effort; the retried request surfaces any 401.
            try? await authService.refreshAccessToken()
        }
        request = try await authService.authorize(request)
        return true
    }

    /// Sends a credentialed request. On HTTP 401 to a request that carried credentials, the token
    /// is refreshed once (or a DPoP nonce challenge is adopted) and the request is retried once,
    /// rebuilt by `makeRequest` so the original method, headers and body are preserved.
    private func send(_ makeRequest: () throws -> URLRequest) async throws -> (Data, URLResponse) {
        var request = try makeRequest()
        let credentialed = try await authorize(&request)
        let (data, response) = try await session.data(for: request)
        guard credentialed, let http = response as? HTTPURLResponse, http.statusCode == 401 else {
            return (data, response)
        }

        if authService?.handleDPoPNonceChallenge(from: http) == true {
            var retried = try makeRequest()
            try await authorize(&retried)
            return try await session.data(for: retried)
        }

        var retried = try makeRequest()
        try await authorize(&retried, forceRefresh: true)
        return try await session.data(for: retried)
    }

    private func get(_ path: APIPath, query: [URLQueryItem] = []) async throws -> (Data, URLResponse) {
        try await send { try self.request(path, query: query) }
    }

    /// POST with an optional JSON body. The body is re-serialized on retry from the same value.
    private func post(_ path: APIPath, json: [String: Any]? = nil) async throws -> (Data, URLResponse) {
        try await send {
            var request = try self.request(path)
            request.httpMethod = "POST"
            if let json {
                request.setValue("application/json", forHTTPHeaderField: "Content-Type")
                request.httpBody = try JSONSerialization.data(withJSONObject: json)
            }
            return request
        }
    }

    private func delete(_ path: APIPath) async throws -> (Data, URLResponse) {
        try await send {
            var request = try self.request(path)
            request.httpMethod = "DELETE"
            return request
        }
    }

    // MARK: - Tenant Kill Switch

    func fetchTenantKillSwitch() async throws -> TenantKillSwitchState {
        try await sendTenantKillSwitchRequest(enabled: nil)
    }

    func setTenantKillSwitch(enabled: Bool) async throws -> TenantKillSwitchState {
        try await sendTenantKillSwitchRequest(enabled: enabled)
    }

    private func sendTenantKillSwitchRequest(enabled: Bool?) async throws -> TenantKillSwitchState {
        let isMutation = enabled != nil
        let data: Data
        let response: URLResponse
        do {
            (data, response) = try await send {
                var request = try self.request(.path("v1/tenants/me/kill-switch"))
                request.cachePolicy = .reloadIgnoringLocalCacheData
                request.httpMethod = isMutation ? "POST" : "GET"
                if let enabled {
                    request.setValue("application/json", forHTTPHeaderField: "Content-Type")
                    request.httpBody = try JSONSerialization.data(withJSONObject: ["enabled": enabled])
                }
                return request
            }
        } catch {
            throw TenantKillSwitchError.transport(isMutation: isMutation)
        }
        guard let http = response as? HTTPURLResponse else {
            throw TenantKillSwitchError.transport(isMutation: isMutation)
        }
        guard (200...299).contains(http.statusCode) else {
            throw TenantKillSwitchError.httpStatus(http.statusCode, isMutation: isMutation)
        }
        guard let decoded = try? JSONDecoder().decode(TenantKillSwitchState.self, from: data),
              decoded.isValid else {
            throw TenantKillSwitchError.invalidPayload(isMutation: isMutation)
        }
        return decoded
    }

    // MARK: - SSE Connection

    func connectToMonitorStream() {
        disconnectStream()

        // Track if we've received at least one event (for setting isConnected)
        var hasReceivedFirstEvent = false

        let delegate = SSEDelegate(
            onEvent: { [weak self] event in
                Task { @MainActor in
                    guard let self = self else { return }

                    // Set connected on first successful event
                    if !hasReceivedFirstEvent {
                        hasReceivedFirstEvent = true
                        self.isConnected = true
                        self.connectionError = nil
                        self.reconnectAttempts = 0  // Reset on successful connection
                    }

                    self.handleSSEEvent(event)
                }
            },
            onError: { [weak self] error in
                Task { @MainActor in
                    guard let self = self else { return }
                    self.isConnected = false
                    self.connectionError = error.localizedDescription
                    self.onError?(error)
                    self.scheduleReconnect()
                }
            },
            onComplete: { [weak self] in
                Task { @MainActor in
                    guard let self = self else { return }
                    self.isConnected = false
                    self.onDisconnect?()
                    self.scheduleReconnect()
                }
            },
            onUnauthorized: { [weak self] in
                Task { @MainActor in
                    // The next reconnect must mint a fresh token before opening the stream.
                    self?.streamRequiresRefresh = true
                }
            }
        )

        // The delegate refuses redirects; credentials are attached before the task starts.
        let streamSession = NetworkSession.make(delegate: delegate)
        sseSession = streamSession

        // Don't set isConnected = true here - wait for first event
        connectionError = nil
        streamStartTask = Task { [weak self] in
            guard let self = self else { return }
            do {
                var request = try self.request(.path("v1/monitor/stream"))
                request.setValue(Self.eventStreamAccept, forHTTPHeaderField: "Accept")
                request.setValue("no-cache", forHTTPHeaderField: "Cache-Control")
                request.cachePolicy = .reloadIgnoringLocalCacheData
                let forceRefresh = self.streamRequiresRefresh
                self.streamRequiresRefresh = false
                try await self.authorize(&request, forceRefresh: forceRefresh)
                // A newer connect/disconnect may have run while the token refreshed.
                guard !Task.isCancelled, self.sseSession === streamSession else { return }
                let task = streamSession.dataTask(with: request)
                self.eventSourceTask = task
                task.resume()
            } catch {
                guard !Task.isCancelled else { return }
                self.isConnected = false
                self.connectionError = error.localizedDescription
                self.onError?(error)
                self.scheduleReconnect()
            }
        }
    }

    func disconnectStream() {
        reconnectTask?.cancel()
        reconnectTask = nil
        streamStartTask?.cancel()
        streamStartTask = nil
        eventSourceTask?.cancel()
        eventSourceTask = nil
        sseSession?.invalidateAndCancel()
        sseSession = nil
        isConnected = false
        reconnectAttempts = 0
    }

    private func scheduleReconnect() {
        guard reconnectAttempts < maxReconnectAttempts else {
            connectionError = "Failed to reconnect after \(maxReconnectAttempts) attempts"
            return
        }

        reconnectTask?.cancel()
        reconnectTask = Task { [weak self] in
            guard let self = self else { return }
            let delay = pow(2.0, Double(self.reconnectAttempts)) // Exponential backoff: 1, 2, 4, 8, 16 seconds
            try? await Task.sleep(nanoseconds: UInt64(delay * 1_000_000_000))
            guard !Task.isCancelled else { return }
            self.reconnectAttempts += 1
            self.connectToMonitorStream()
        }
    }

    private func handleSSEEvent(_ event: SSEEvent) {
        switch event.event {
        case "message":
            if let data = event.data.data(using: .utf8),
               let message = try? jsonDecoder.decode(Message.self, from: data) {
                onMessage?(message)
            }
        case "agent_status":
            if let data = event.data.data(using: .utf8),
               let agent = try? jsonDecoder.decode(Agent.self, from: data) {
                onAgentStatus?(agent)
            }
        default:
            break
        }
    }

    // MARK: - REST API

    func fetchAgents() async throws -> [Agent] {
        let (data, _) = try await get(.path("v1/monitor/agents"))
        return try jsonDecoder.decode([Agent].self, from: data)
    }

    func fetchMessages(limit: Int = 100) async throws -> [Message] {
        let (data, _) = try await get(.path("v1/monitor/messages"), query: [URLQueryItem(name: "limit", value: "\(limit)")])
        return try jsonDecoder.decode([Message].self, from: data)
    }

    func fetchMessageCount() async throws -> Int {
        let (data, _) = try await get(.path("v1/monitor/messages/count"))
        let response = try jsonDecoder.decode(MessageCountResponse.self, from: data)
        return response.total
    }

    func searchMessages(query: String, limit: Int = 100) async throws -> [Message] {
        let (data, _) = try await get(.path("v1/monitor/messages/search"), query: [
            URLQueryItem(name: "q", value: query),
            URLQueryItem(name: "limit", value: "\(limit)")
        ])

        struct SearchResponse: Codable {
            let results: [Message]
        }

        let response = try jsonDecoder.decode(SearchResponse.self, from: data)
        return response.results
    }

    func sendIntervention(agentId: String, message: String) async throws {
        let (_, response) = try await post(.path("v1/monitor/intervene"), json: [
            "agent_id": agentId,
            "message": message,
            "timestamp": Self.iso8601Output.string(from: Date())
        ])
        guard let httpResponse = response as? HTTPURLResponse, httpResponse.statusCode == 200 else {
            throw A2AError.interventionFailed
        }
    }

    // MARK: - OpenCode API

    func fetchOpenCodeStatus() async throws -> OpenCodeStatus {
        let (data, response) = try await get(.path("v1/agent/status"))
        try checkHTTPResponse(response)
        return try jsonDecoder.decode(OpenCodeStatus.self, from: data)
    }

    func fetchModels() async throws -> ModelsResponse {
        let (data, _) = try await get(.path("v1/agent/models"))
        return try jsonDecoder.decode(ModelsResponse.self, from: data)
    }

    func fetchCodebases() async throws -> [Codebase] {
        let (data, response) = try await get(.path("v1/agent/workspaces"))
        try checkHTTPResponse(response)
        return try jsonDecoder.decode([Codebase].self, from: data)
    }

    func registerCodebase(name: String, path: String, description: String?) async throws -> Codebase {
        var body: [String: Any] = [
            "name": name,
            "path": path
        ]
        if let description = description {
            body["description"] = description
        }
        let (data, _) = try await post(.path("v1/agent/workspaces"), json: body)

        struct CodebaseResponse: Codable {
            let success: Bool
            let codebase: Codebase

            enum CodingKeys: String, CodingKey {
                case success, codebase = "workspace"
            }
        }

        let response = try jsonDecoder.decode(CodebaseResponse.self, from: data)
        return response.codebase
    }

    func unregisterCodebase(id: String) async throws {
        let (_, response) = try await delete(.path("v1/agent/workspaces").appendingID(id))
        guard let httpResponse = response as? HTTPURLResponse, httpResponse.statusCode == 200 else {
            throw A2AError.deleteFailed
        }
    }

    func triggerAgent(codebaseId: String, prompt: String, agent: String = "build", model: String? = nil) async throws -> TriggerResponse {
        var body: [String: Any] = [
            "prompt": prompt,
            "agent": agent
        ]
        if let model = model, !model.isEmpty {
            body["model"] = model
        }
        let (data, response) = try await post(.path("v1/agent/workspaces").appendingID(codebaseId).appending("trigger"), json: body)
        try checkHTTPResponse(response)
        return try jsonDecoder.decode(TriggerResponse.self, from: data)
    }

    func interruptAgent(codebaseId: String) async throws {
        _ = try await post(.path("v1/agent/workspaces").appendingID(codebaseId).appending("interrupt"))
    }

    func stopAgent(codebaseId: String) async throws {
        _ = try await post(.path("v1/agent/workspaces").appendingID(codebaseId).appending("stop"))
    }

    func startWatchMode(codebaseId: String, interval: Int = 5) async throws {
        _ = try await post(.path("v1/agent/workspaces").appendingID(codebaseId).appending("watch/start"), json: ["interval": interval])
    }

    func stopWatchMode(codebaseId: String) async throws {
        _ = try await post(.path("v1/agent/workspaces").appendingID(codebaseId).appending("watch/stop"))
    }

    // MARK: - Task API

    func fetchSessions(codebaseId: String) async throws -> [SessionSummary] {
        let (data, _) = try await get(.path("v1/agent/workspaces").appendingID(codebaseId).appending("sessions"))

        struct SessionsResponse: Codable {
            let sessions: [SessionSummary]
        }

        let response = try jsonDecoder.decode(SessionsResponse.self, from: data)
        return response.sessions
    }

    func fetchSessionMessages(codebaseId: String, sessionId: String, limit: Int = 100) async throws -> [SessionMessage] {
        let path = APIPath.path("v1/agent/workspaces").appendingID(codebaseId).appending("sessions").appendingID(sessionId).appending("messages")
        let (data, _) = try await get(path, query: [URLQueryItem(name: "limit", value: "\(limit)")])

        struct MessagesResponse: Codable {
            let messages: [SessionMessage]
            let sessionId: String?

            enum CodingKeys: String, CodingKey {
                case messages
                case sessionId = "session_id"
            }
        }

        let response = try jsonDecoder.decode(MessagesResponse.self, from: data)
        return response.messages
    }

    func resumeSession(
        codebaseId: String,
        sessionId: String,
        prompt: String?,
        agent: String = "build",
        model: String? = nil
    ) async throws -> Bool {
        let response = try await resumeSessionDetailed(
            codebaseId: codebaseId,
            sessionId: sessionId,
            prompt: prompt,
            agent: agent,
            model: model
        )
        return response.success
    }

    func resumeSessionDetailed(
        codebaseId: String,
        sessionId: String,
        prompt: String?,
        agent: String = "build",
        model: String? = nil
    ) async throws -> ResumeSessionResponse {
        var body: [String: Any] = [
            "prompt": prompt ?? NSNull(),
            "agent": agent,
        ]
        if let model {
            body["model"] = model
        }
        let path = APIPath.path("v1/agent/workspaces").appendingID(codebaseId).appending("sessions").appendingID(sessionId).appending("resume")
        let (data, response) = try await post(path, json: body)
        guard let http = response as? HTTPURLResponse, (200..<300).contains(http.statusCode) else {
            throw A2AError.invalidResponse
        }

        // Preferred: strongly-typed decode.
        if let decoded = try? jsonDecoder.decode(ResumeSessionResponse.self, from: data) {
            return decoded
        }

        // Secondary path for unexpected shapes.
        if let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
           let success = obj["success"] as? Bool {
            return ResumeSessionResponse(
                success: success,
                message: obj["message"] as? String,
                taskId: obj["task_id"] as? String,
                sessionId: obj["session_id"] as? String,
                newSessionId: obj["new_session_id"] as? String,
                activeSessionId: obj["active_session_id"] as? String,
                error: obj["error"] as? String
            )
        }

        return ResumeSessionResponse(success: true, message: nil, taskId: nil, sessionId: sessionId, newSessionId: nil, activeSessionId: sessionId, error: nil)
    }

    func fetchTasks() async throws -> [AgentTask] {
        let (data, response) = try await get(.path("v1/agent/tasks"))
        try checkHTTPResponse(response, data: data)
        return try jsonDecoder.decode([AgentTask].self, from: data)
    }

    // A detail sheet owns its stream independently of the agent monitor.
    func followTask(workspace: String, taskID: String, update: ([String]) -> Void) async throws {
        guard !workspace.isEmpty, workspace != ".", workspace != "..",
              !workspace.contains("/"), !workspace.contains("\\") else { throw A2AError.invalidResponse }
        let path = APIPath.path("v1/agent/workspaces").appendingID(workspace).appending("events")
        var request = try self.request(path)
        guard try await authorize(&request) else { throw A2AError.invalidResponse }
        request.setValue(Self.eventStreamAccept, forHTTPHeaderField: "Accept")
        request.cachePolicy = .reloadIgnoringLocalCacheData
        var (bytes, response) = try await session.bytes(for: request)
        if let http = response as? HTTPURLResponse, http.statusCode == 401 {
            // Token rejected mid-session: refresh once and re-open the stream.
            bytes.task.cancel()
            var retried = try self.request(path)
            guard try await authorize(&retried, forceRefresh: true) else { throw A2AError.invalidResponse }
            retried.setValue(Self.eventStreamAccept, forHTTPHeaderField: "Accept")
            retried.cachePolicy = .reloadIgnoringLocalCacheData
            (bytes, response) = try await session.bytes(for: retried)
        }
        defer { bytes.task.cancel() }
        try checkHTTPResponse(response)
        guard response.mimeType == "text/event-stream" else { throw A2AError.invalidResponse }
        try Task.checkCancellation()
        update([])
        var activity = TaskActivity(workspace: workspace, taskID: taskID)
        for try await line in bytes.lines {
            try Task.checkCancellation()
            if activity.read(line) { update(activity.items) }
        }
    }

    func fetchTask(taskId: String) async throws -> AgentTask {
        let (data, response) = try await get(.path("v1/agent/tasks").appendingID(taskId))
        try checkHTTPResponse(response, data: data)
        return try jsonDecoder.decode(AgentTask.self, from: data)
    }

    func createTask(codebaseId: String, title: String, description: String, priority: TaskPriority, context: String?, agentType: String = "build", targetWorkerId: String? = nil, model: String? = nil, targetAgentName: String? = nil, resumeSessionId: String? = nil, contextId: String? = nil) async throws -> AgentTask {
        var body: [String: Any] = [
            "title": title,
            "prompt": description,
            "priority": priority.rawValue,
            "agent_type": agentType
        ]
        if let model, !model.isEmpty { body["model"] = model }
        var metadata: [String: String] = [:]
        if let context { metadata["context"] = context }
        if let targetWorkerId, !targetWorkerId.isEmpty {
            metadata["target_worker_id"] = targetWorkerId
        }
        if !metadata.isEmpty { body["metadata"] = metadata }
        if let targetAgentName, !targetAgentName.isEmpty { metadata["target_agent_name"] = targetAgentName; body["metadata"] = metadata }
        if let resumeSessionId, !resumeSessionId.isEmpty { metadata["resume_session_id"] = resumeSessionId; body["metadata"] = metadata }
        if let contextId, !contextId.isEmpty { metadata["context_id"] = contextId; body["metadata"] = metadata }

        let (data, response) = try await post(.path("v1/agent/workspaces").appendingID(codebaseId).appending("tasks"), json: body)
        try checkHTTPResponse(response, data: data)
        struct TaskResponse: Decodable {
            let task: AgentTask
        }
        return try jsonDecoder.decode(TaskResponse.self, from: data).task
    }

    func cancelTask(taskId: String) async throws {
        let (data, response) = try await post(.path("v1/agent/tasks").appendingID(taskId).appending("cancel"))
        try checkHTTPResponse(response, data: data)
    }

    // MARK: - OpenCode Events SSE (Agent Output Streaming)

    /// Opens the workspace event stream once credentials are attached. Returns nil: the data task
    /// only exists after the asynchronous authorization step, so cancel with
    /// `disconnectAgentEvents()` instead.
    func connectToAgentEvents(codebaseId: String, onEvent: @escaping (AgentEvent) -> Void) -> URLSessionDataTask? {
        agentEventsSession?.invalidateAndCancel()
        agentEventsSession = nil
        let delegate = AgentEventSSEDelegate(onEvent: onEvent)
        let eventsSession = NetworkSession.make(delegate: delegate)
        agentEventsSession = eventsSession
        Task { [weak self] in
            guard let self = self else { return }
            do {
                var request = try self.request(.path("v1/agent/workspaces").appendingID(codebaseId).appending("events"))
                request.setValue(Self.eventStreamAccept, forHTTPHeaderField: "Accept")
                request.setValue("no-cache", forHTTPHeaderField: "Cache-Control")
                try await self.authorize(&request)
                guard !Task.isCancelled, self.agentEventsSession === eventsSession else { return }
                eventsSession.dataTask(with: request).resume()
            } catch {
                self.agentEventsSession?.invalidateAndCancel()
                self.agentEventsSession = nil
            }
        }
        return nil
    }

    func disconnectAgentEvents() {
        agentEventsSession?.invalidateAndCancel()
        agentEventsSession = nil
    }

    func fetchSessionMessages(codebaseId: String, limit: Int = 50) async throws -> [SessionMessage] {
        let (data, _) = try await get(.path("v1/agent/workspaces").appendingID(codebaseId).appending("messages"), query: [URLQueryItem(name: "limit", value: "\(limit)")])

        struct MessagesResponse: Codable {
            let messages: [SessionMessage]
            let sessionId: String?

            enum CodingKeys: String, CodingKey {
                case messages
                case sessionId = "session_id"
            }
        }

        let response = try jsonDecoder.decode(MessagesResponse.self, from: data)
        return response.messages
    }

    func fetchAgentStatus(codebaseId: String) async throws -> AgentStatusResponse {
        let (data, _) = try await get(.path("v1/agent/workspaces").appendingID(codebaseId).appending("status"))
        return try jsonDecoder.decode(AgentStatusResponse.self, from: data)
    }

    func sendAgentMessage(codebaseId: String, message: String, agent: String? = nil) async throws -> TriggerResponse {
        var body: [String: Any] = ["message": message]
        if let agent = agent {
            body["agent"] = agent
        }
        let (data, response) = try await post(.path("v1/agent/workspaces").appendingID(codebaseId).appending("message"), json: body)
        try checkHTTPResponse(response, data: data)
        return try jsonDecoder.decode(TriggerResponse.self, from: data)
    }

    // MARK: - Worker API

    func fetchWorkers() async throws -> [Worker] {
        let (data, _) = try await get(.path("v1/agent/workers"))
        return try jsonDecoder.decode([Worker].self, from: data)
    }

    func registerWorker(workerId: String, name: String, capabilities: [String], hostname: String?) async throws -> Worker {
        var body: [String: Any] = [
            "worker_id": workerId,
            "name": name,
            "capabilities": capabilities
        ]
        if let hostname = hostname {
            body["hostname"] = hostname
        }
        let (data, _) = try await post(.path("v1/agent/workers/register"), json: body)

        struct WorkerResponse: Codable {
            let success: Bool
            let worker: Worker
        }

        let response = try jsonDecoder.decode(WorkerResponse.self, from: data)
        return response.worker
    }

    func unregisterWorker(workerId: String) async throws {
        let (_, response) = try await post(.path("v1/agent/workers").appendingID(workerId).appending("unregister"))
        try checkHTTPResponse(response)
    }

    func workerHeartbeat(workerId: String) async throws {
        let (_, response) = try await post(.path("v1/agent/workers").appendingID(workerId).appending("heartbeat"))
        try checkHTTPResponse(response)
    }

    // MARK: - Watch Mode Status

    func fetchWatchStatus(codebaseId: String) async throws -> WatchStatus {
        let (data, response) = try await get(.path("v1/agent/workspaces").appendingID(codebaseId).appending("watch/status"))
        try checkHTTPResponse(response)
        return try jsonDecoder.decode(WatchStatus.self, from: data)
    }

    // MARK: - Monitor Stats

    func fetchStats() async throws -> ServerStats {
        let (data, response) = try await get(.path("v1/monitor/stats"))
        try checkHTTPResponse(response)
        return try jsonDecoder.decode(ServerStats.self, from: data)
    }

    // MARK: - APNs Push Device Registration

    func registerAPNsDeviceToken(_ tokenHex: String, bundleId: String = "com.a2a.monitor", sandbox: Bool = false) async {
        let payload: [String: Any] = [
            "device_token": tokenHex,
            "platform": "ios",
            "bundle_id": bundleId,
            "sandbox": sandbox
        ]
        guard JSONSerialization.isValidJSONObject(payload) else { return }

        for path in [APIPath.path("v1/notifications/apns/register"), .path("v1/auth/device-token")] {
            guard let (_, response) = try? await post(path, json: payload),
                  let http = response as? HTTPURLResponse,
                  (200..<300).contains(http.statusCode) else {
                continue
            }
            return
        }
    }

    // MARK: - Unified Agent Control Plane (/v1/agent)
    //
    // Deeper insight into the codetether-agent fleet: runtime sessions
    // (the harvester/agent session store), richly-classified workers,
    // worker profiles, and per-worker agent definitions.

    /// List codetether-agent runtime sessions, optionally filtered by project.
    func fetchRuntimeSessions(projectId: String? = nil, limit: Int = 50, offset: Int = 0) async throws -> RuntimeSessionsResponse {
        var items = [
            URLQueryItem(name: "limit", value: "\(limit)"),
            URLQueryItem(name: "offset", value: "\(offset)")
        ]
        if let projectId, !projectId.isEmpty {
            items.append(URLQueryItem(name: "project_id", value: projectId))
        }
        let (data, response) = try await get(.path("v1/agent/runtime/sessions"), query: items)
        try checkHTTPResponse(response)
        return try jsonDecoder.decode(RuntimeSessionsResponse.self, from: data)
    }

    /// Fetch a single runtime session's metadata.
    func fetchRuntimeSession(sessionId: String) async throws -> RuntimeSession {
        let (data, response) = try await get(.path("v1/agent/runtime/sessions").appendingID(sessionId))
        try checkHTTPResponse(response)
        return try jsonDecoder.decode(RuntimeSessionResponse.self, from: data).session
    }

    /// Fetch the message/turn history for a runtime session.
    func fetchRuntimeSessionMessages(sessionId: String, limit: Int = 50, offset: Int = 0) async throws -> [RuntimeSessionMessage] {
        let (data, response) = try await get(.path("v1/agent/runtime/sessions").appendingID(sessionId).appending("messages"), query: [
            URLQueryItem(name: "limit", value: "\(limit)"),
            URLQueryItem(name: "offset", value: "\(offset)")
        ])
        try checkHTTPResponse(response)
        return try jsonDecoder.decode(RuntimeSessionMessagesResponse.self, from: data).messages
    }

    /// List registered workers with the server's runtime classification and
    /// harvester annotations. `onlineOnly` and `excludeOfflineHours` mirror the
    /// server-side filters.
    func fetchAgentWorkers(search: String? = nil, onlineOnly: Bool = false, excludeOfflineHours: Int? = 24) async throws -> [AgentWorker] {
        var items: [URLQueryItem] = []
        if let search, !search.isEmpty {
            items.append(URLQueryItem(name: "search", value: search))
        }
        if onlineOnly {
            items.append(URLQueryItem(name: "online_only", value: "true"))
        }
        if let excludeOfflineHours {
            items.append(URLQueryItem(name: "exclude_offline_hours", value: "\(excludeOfflineHours)"))
        }
        let (data, response) = try await get(.path("v1/agent/workers"), query: items)
        try checkHTTPResponse(response)
        return try jsonDecoder.decode([AgentWorker].self, from: data)
    }

    /// Fetch a single worker's detailed record.
    func fetchAgentWorker(workerId: String) async throws -> AgentWorker {
        let (data, _) = try await get(.path("v1/agent/workers").appendingID(workerId))
        return try jsonDecoder.decode(AgentWorker.self, from: data)
    }

    /// List the agent definitions a specific worker supports.
    func fetchWorkerAgents(workerId: String) async throws -> [WorkerAgentDefinition] {
        let (data, _) = try await get(.path("v1/agent/workers").appendingID(workerId).appending("agents"))
        return try jsonDecoder.decode([WorkerAgentDefinition].self, from: data)
    }

    /// List reusable worker provisioning profiles (builtins + user-owned).
    func fetchWorkerProfiles(builtinOnly: Bool = false) async throws -> [WorkerProfile] {
        let (data, _) = try await get(.path("v1/agent/worker-profiles"), query: builtinOnly ? [URLQueryItem(name: "builtin_only", value: "true")] : [])
        return try jsonDecoder.decode([WorkerProfile].self, from: data)
    }

    // MARK: - Export

    func exportMessagesJSON(limit: Int = 10000, allMessages: Bool = false) async throws -> Data {
        let (data, response) = try await get(.path("v1/monitor/export/json"), query: [
            URLQueryItem(name: "limit", value: "\(limit)"),
            URLQueryItem(name: "all_messages", value: allMessages ? "true" : "false")
        ])
        try checkHTTPResponse(response)
        return data
    }
}

// MARK: - SSE Support

struct SSEEvent {
    var event: String = ""
    var data: String = ""
    var id: String?
}

/// Monitor stream delegate. Refuses redirects (credentials never leave the configured host) and
/// reports a 401 before the server closes the stream so the client can refresh before reconnecting.
class SSEDelegate: NSObject, URLSessionDataDelegate {
    private var onEvent: (SSEEvent) -> Void
    private var onError: ((Error) -> Void)?
    private var onComplete: (() -> Void)?
    private var onUnauthorized: (() -> Void)?
    private var buffer = ""
    private var reportedUnauthorized = false

    init(
        onEvent: @escaping (SSEEvent) -> Void,
        onError: ((Error) -> Void)? = nil,
        onComplete: (() -> Void)? = nil,
        onUnauthorized: (() -> Void)? = nil
    ) {
        self.onEvent = onEvent
        self.onError = onError
        self.onComplete = onComplete
        self.onUnauthorized = onUnauthorized
    }

    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest,
        completionHandler: @escaping (URLRequest?) -> Void
    ) {
        completionHandler(nil)
    }

    func urlSession(
        _ session: URLSession,
        dataTask: URLSessionDataTask,
        didReceive response: URLResponse,
        completionHandler: @escaping (URLSession.ResponseDisposition) -> Void
    ) {
        if let http = response as? HTTPURLResponse, http.statusCode == 401, !reportedUnauthorized {
            reportedUnauthorized = true
            onUnauthorized?()
        }
        completionHandler(.allow)
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
        guard let string = String(data: data, encoding: .utf8) else { return }
        buffer += string
        processBuffer()
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        if let error = error {
            // Ignore cancellation errors (user-initiated disconnect)
            if (error as NSError).code == NSURLErrorCancelled {
                return
            }
            onError?(error)
        } else {
            // Connection completed without error (server closed connection)
            onComplete?()
        }
    }

    func urlSession(_ session: URLSession, didBecomeInvalidWithError error: Error?) {
        if let error = error {
            onError?(error)
        }
    }

    private func processBuffer() {
        let lines = buffer.components(separatedBy: "\n\n")

        for i in 0..<(lines.count - 1) {
            let eventString = lines[i]
            var event = SSEEvent()

            for line in eventString.components(separatedBy: "\n") {
                if line.hasPrefix("event:") {
                    event.event = String(line.dropFirst(6)).trimmingCharacters(in: .whitespaces)
                } else if line.hasPrefix("data:") {
                    event.data += String(line.dropFirst(5)).trimmingCharacters(in: .whitespaces)
                } else if line.hasPrefix("id:") {
                    event.id = String(line.dropFirst(3)).trimmingCharacters(in: .whitespaces)
                }
            }

            if !event.event.isEmpty || !event.data.isEmpty {
                onEvent(event)
            }
        }

        buffer = lines.last ?? ""
    }
}

// MARK: - Errors

enum A2AError: LocalizedError {
    case interventionFailed
    case deleteFailed
    case connectionFailed
    case invalidResponse
    case invalidBaseURL
    case sessionsStopped
    case httpFailure(Int)

    var errorDescription: String? {
        switch self {
        case .interventionFailed: return "Failed to send intervention"
        case .deleteFailed: return "Failed to delete resource"
        case .connectionFailed: return "Failed to connect to server"
        case .invalidResponse: return "Invalid response from server"
        case .invalidBaseURL: return "The configured server address cannot be used. Check it in Settings."
        case .sessionsStopped: return "New sessions are blocked by the tenant kill switch. Allow new sessions in Tenant Sessions before retrying."
        case .httpFailure(let status):
            switch status {
            case 401: return "Your sign-in has expired. Sign in again to reconnect."
            case 403: return "Your account does not have access to this agent or project."
            case 404: return "This agent, project, or task is no longer registered. Refresh the list."
            case 409: return "The selected agent or project is not ready. Refresh and try again."
            case 422: return "The server rejected this request. Check the selected agent, project, and model."
            case 429: return "The server is busy or rate-limited. Wait briefly, then retry."
            case 500...599: return "The platform is temporarily unavailable (HTTP \(status)). Retry when it reconnects."
            default: return "Server request failed (HTTP \(status))."
            }
        }
    }
}

// MARK: - Date Parsing

/// Thread-safe server date parser that reuses cached `DateFormatter` instances
/// and remembers the last successful format so repeated decodes of large
/// payloads (hundreds of messages) skip re-trying every candidate format.
final class ServerDateParser {
    static let shared = ServerDateParser()

    private static let formats = [
        "yyyy-MM-dd'T'HH:mm:ss.SSSSSS",  // Python isoformat with microseconds
        "yyyy-MM-dd'T'HH:mm:ss.SSS",      // With milliseconds
        "yyyy-MM-dd'T'HH:mm:ss",          // Without fractional seconds
        "yyyy-MM-dd'T'HH:mm:ssZ",         // With Z timezone
        "yyyy-MM-dd'T'HH:mm:ss.SSSSSSZ",  // With microseconds and Z
        "yyyy-MM-dd'T'HH:mm:ss.SSSZ",     // With milliseconds and Z
    ]

    // Pre-built formatters, created once. Guarded by `lock` for thread safety
    // because JSONDecoder may decode off the main thread.
    private let lock = NSLock()
    private let formatters: [DateFormatter]
    private let isoFractional = ISO8601DateFormatter()
    private let isoPlain = ISO8601DateFormatter()
    private var lastGoodIndex = 0

    private init() {
        formatters = Self.formats.map { format in
            let f = DateFormatter()
            f.locale = Locale(identifier: "en_US_POSIX")
            f.timeZone = TimeZone(secondsFromGMT: 0)
            f.dateFormat = format
            return f
        }
        isoFractional.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        isoPlain.formatOptions = [.withInternetDateTime]
    }

    func date(from string: String) -> Date? {
        lock.lock()
        defer { lock.unlock() }

        // Try the last successful format first.
        if let date = formatters[lastGoodIndex].date(from: string) {
            return date
        }

        for index in formatters.indices where index != lastGoodIndex {
            if let date = formatters[index].date(from: string) {
                lastGoodIndex = index
                return date
            }
        }

        if let date = isoFractional.date(from: string) { return date }
        if let date = isoPlain.date(from: string) { return date }
        return nil
    }
}
