import SwiftUI
import Combine

/// Main ViewModel for the A2A Monitor app
@MainActor
class MonitorViewModel: ObservableObject {
    // MARK: - Published State

    // Connection
    @Published var isConnected = false
    @Published var connectionError: String?

    // OpenCode
    @Published var openCodeStatus: OpenCodeStatus?
    @Published var codebases: [Codebase] = []
    @Published var availableModels: [AIModel] = []
    @Published var defaultModel: String?

    // Agents
    @Published var agents: [Agent] = []

    // Messages
    @Published var messages: [Message] = []
    @Published var totalStoredMessages: Int = 0
    @Published var messageFilter: MessageType?
    @Published var searchQuery: String = ""
    /// Cached result of filtering `messages` by `messageFilter`/`searchQuery`.
    /// Recomputed only when one of those inputs changes (see setupCallbacks),
    /// instead of re-filtering on every SwiftUI body evaluation.
    @Published private(set) var filteredMessages: [Message] = []

    // Sessions
    @Published var sessions: [SessionSummary] = []
    @Published var selectedSessionsCodebaseId: String?
    @Published var sessionMessages: [SessionMessage] = []

    // Tasks
    @Published var tasks: [AgentTask] = []
    @Published var taskFilter: TaskStatus?
    @Published private(set) var taskLoadFailed = false

    // Unified codetether-agent control plane
    @Published var runtimeSessions: [RuntimeSession] = []
    @Published var agentWorkers: [AgentWorker] = []
    @Published var workerProfiles: [WorkerProfile] = []
    @Published var selectedRuntimeSessionMessages: [RuntimeSessionMessage] = []

    // Agent Output
    @Published var agentOutputs: [String: [OutputEntry]] = [:]
    @Published var selectedCodebaseForOutput: String?
    @Published var autoScrollOutput = true

    // Statistics
    @Published var stats = MonitorStats()

    // Command History
    @Published var lastCommand: String?

    // UI State
    @Published var isLoading = false
    @Published var showingTriggerSheet = false
    @Published var showingTaskSheet = false
    @Published var showingRegisterSheet = false
    @Published var selectedCodebase: Codebase?

    // Tenant Kill Switch
    @Published var killSwitchState: TenantKillSwitchState?
    @Published var killSwitchBusy = false
    @Published var killSwitchError: String?

    // MARK: - Private

    private let client: A2AClient
    lazy var workSessionController = WorkSessionController(client: client)
    private var refreshTimer: Timer?
    private var cancellables = Set<AnyCancellable>()

    // MARK: - Settings

    @AppStorage("serverURL") var serverURL = "https://api.codetether.run" {
        didSet {
            client.updateBaseURL(serverURL)
        }
    }

    @AppStorage("refreshInterval") var refreshInterval: Double = 5.0

    // MARK: - Init

    init(client: A2AClient? = nil) {
        self.client = client ?? A2AClient(baseURL: UserDefaults.standard.string(forKey: "serverURL") ?? "https://api.codetether.run")
        setupCallbacks()
    }

    // MARK: - Auth Integration

    /// Set the auth service to enable authenticated requests
    func setAuthService(_ authService: AuthService) {
        client.authService = authService
        // Also sync the base URL
        client.updateBaseURL(serverURL)
    }

    /// Update server URL from login/settings
    func updateServerURL(_ url: String) {
        serverURL = url
        client.updateBaseURL(url)
    }

    // MARK: - Setup

    private func setupCallbacks() {
        client.onMessage = { [weak self] message in
            Task { @MainActor in
                self?.handleNewMessage(message)
            }
        }

        client.onAgentStatus = { [weak self] agent in
            Task { @MainActor in
                self?.updateAgentStatus(agent)
            }
        }

        client.onError = { [weak self] error in
            Task { @MainActor in
                self?.connectionError = error.localizedDescription
                self?.isConnected = false
            }
        }

        client.onDisconnect = { [weak self] in
            Task { @MainActor in
                self?.isConnected = false
            }
        }

        // Observe client's isConnected state
        client.$isConnected
            .receive(on: DispatchQueue.main)
            .sink { [weak self] connected in
                self?.isConnected = connected
            }
            .store(in: &cancellables)

        // Observe client's connectionError state
        client.$connectionError
            .receive(on: DispatchQueue.main)
            .sink { [weak self] error in
                self?.connectionError = error
            }
            .store(in: &cancellables)

        // Recompute the cached filtered-messages list only when its inputs
        // change. Search text is debounced so typing doesn't refilter on every
        // keystroke; messages/filter changes apply immediately.
        Publishers.CombineLatest3(
            $messages,
            $messageFilter,
            $searchQuery.debounce(for: .milliseconds(200), scheduler: DispatchQueue.main)
        )
        .sink { [weak self] _, _, _ in
            self?.recomputeFilteredMessages()
        }
        .store(in: &cancellables)
    }

    // MARK: - Connection

    func connect(loadMonitorData: Bool = true) {
        if loadMonitorData { client.connectToMonitorStream() }
        // Don't set isConnected here - let it be driven by client state via Combine

        // Initial data load
        Task {
            if loadMonitorData { await loadInitialData() }
            else { await loadCodebases() }
        }

        // Start refresh timer
        if loadMonitorData { startRefreshTimer() }
    }

    func disconnect() {
        client.disconnectStream()
        // isConnected will be updated via Combine subscription
        stopRefreshTimer()
    }

    func reconnect() {
        disconnect()
        connect()
    }

    func handleSceneBecameActive(onCommandTab: Bool) {
        if !onCommandTab {
            connect(loadMonitorData: true)
        }
    }

    func handleSceneEnteredBackground() {
        stopRefreshTimer()
    }

    func syncAPNsTokenIfAvailable() async {
        guard let token = NotificationService.shared.deviceTokenHex, !token.isEmpty else { return }
        #if DEBUG
        let sandbox = true
        #else
        let sandbox = false
        #endif
        await client.registerAPNsDeviceToken(token, bundleId: Bundle.main.bundleIdentifier ?? "com.a2a.monitor", sandbox: sandbox)
    }

    // MARK: - Refresh Timer

    private func startRefreshTimer() {
        stopRefreshTimer()
        refreshTimer = Timer.scheduledTimer(withTimeInterval: refreshInterval, repeats: true) { [weak self] _ in
            Task { @MainActor [weak self] in
                await self?.refreshData()
            }
        }
    }

    private func stopRefreshTimer() {
        refreshTimer?.invalidate()
        refreshTimer = nil
    }

    // MARK: - Data Loading

    func loadInitialData() async {
        isLoading = true

        async let openCodeTask: () = loadOpenCodeStatus()
        async let codebasesTask: () = loadCodebases()
        async let modelsTask: () = loadModels()
        async let agentsTask: () = loadAgents()
        async let messagesTask: () = loadMessages()
        async let sessionsTask: () = loadSessions()
        async let tasksTask: () = loadTasks()
        async let countTask: () = loadMessageCount()

        _ = await (openCodeTask, codebasesTask, modelsTask, agentsTask, messagesTask, sessionsTask, tasksTask, countTask)

        isLoading = false
    }

    func refreshData() async {
        // The SSE stream already pushes agent_status and new messages live.
        // While connected we only poll the endpoints that have no push channel
        // (codebases, tasks, message count) and skip agents to cut redundant
        // network + battery cost. Models are effectively static and are loaded
        // once in loadInitialData(), so they are never re-fetched here.
        await loadCodebases()
        await loadTasks()
        await loadMessageCount()

        if !isConnected {
            // No live stream: fall back to polling agents too.
            await loadAgents()
        }
    }

    // MARK: - OpenCode

    func loadOpenCodeStatus() async {
        do {
            openCodeStatus = try await client.fetchOpenCodeStatus()
        } catch {
            print("Failed to load OpenCode status: \(error)")
        }
    }

    func loadCodebases() async {
        do {
            codebases = try await client.fetchCodebases()
        } catch {
            print("Failed to load codebases: \(error)")
        }
    }

    func loadModels() async {
        do {
            let response = try await client.fetchModels()
            availableModels = response.models
            defaultModel = response.default
        } catch {
            print("Failed to load models: \(error)")
            // Fallback models
            availableModels = [
                AIModel(id: "google/gemini-3-flash-preview", name: "Gemini 3 Flash (Preview)", provider: "Google", custom: nil, capabilities: nil),
                AIModel(id: "z-ai/coding-plain-v1", name: "Z.AI Coding Plain v1", provider: "Z.AI Coding Plan", custom: nil, capabilities: nil),
                AIModel(id: "z-ai/coding-plain-v2", name: "Z.AI Coding Plain v2", provider: "Z.AI Coding Plan", custom: nil, capabilities: nil),
                AIModel(id: "anthropic/claude-3-5-sonnet-20241022", name: "Claude 3.5 Sonnet", provider: "Anthropic", custom: nil, capabilities: nil),
                AIModel(id: "openai/gpt-4o", name: "GPT-4o", provider: "OpenAI", custom: nil, capabilities: nil),
            ]
        }
    }

    func registerCodebase(name: String, path: String, description: String?) async throws {
        let codebase = try await client.registerCodebase(name: name, path: path, description: description)
        codebases.append(codebase)
    }

    func unregisterCodebase(_ codebase: Codebase) async throws {
        try await client.unregisterCodebase(id: codebase.id)
        codebases.removeAll { $0.id == codebase.id }
    }

    func triggerAgent(codebase: Codebase, prompt: String, agent: String = "build", model: String? = nil) async throws {
        let response = try await client.triggerAgent(codebaseId: codebase.id, prompt: prompt, agent: agent, model: model)
        if !response.success {
            throw A2AError.interventionFailed
        }
        await loadCodebases()
    }

    func interruptAgent(_ codebase: Codebase) async throws {
        try await client.interruptAgent(codebaseId: codebase.id)
        await loadCodebases()
    }

    func stopAgent(_ codebase: Codebase) async throws {
        try await client.stopAgent(codebaseId: codebase.id)
        await loadCodebases()
    }

    func startWatchMode(_ codebase: Codebase) async throws {
        try await client.startWatchMode(codebaseId: codebase.id)
        await loadCodebases()
    }

    func stopWatchMode(_ codebase: Codebase) async throws {
        try await client.stopWatchMode(codebaseId: codebase.id)
        await loadCodebases()
    }

    // MARK: - Agents

    func loadAgents() async {
        do {
            agents = try await client.fetchAgents()
            stats.totalMessages = agents.reduce(0) { $0 + $1.messagesCount }
        } catch {
            print("Failed to load agents: \(error)")
        }
    }

    private func updateAgentStatus(_ agent: Agent) {
        if let index = agents.firstIndex(where: { $0.id == agent.id }) {
            agents[index] = agent
        } else {
            agents.append(agent)
        }
    }

    // MARK: - Messages

    func loadMessages(limit: Int = 100) async {
        do {
            messages = try await client.fetchMessages(limit: limit)
        } catch {
            print("Failed to load messages: \(error)")
        }
    }

    func loadMessageCount() async {
        do {
            totalStoredMessages = try await client.fetchMessageCount()
        } catch {
            print("Failed to load message count: \(error)")
        }
    }

    func searchMessages(query: String) async {
        guard !query.isEmpty else {
            await loadMessages()
            return
        }

        do {
            messages = try await client.searchMessages(query: query)
        } catch {
            print("Failed to search messages: \(error)")
        }
    }

    private func handleNewMessage(_ message: Message) {
        messages.insert(message, at: 0)
        stats.totalMessages += 1

        // If a task was started elsewhere (e.g., web UI) and the agent emits a message,
        // surface it as a local alert on mobile.
        NotificationService.shared.notifyIfNeeded(for: message)

        // Track tool calls
        if message.type == .tool {
            stats.toolCalls += 1
        }

        // Keep only latest 500 messages in memory
        if messages.count > 500 {
            messages = Array(messages.prefix(500))
        }
    }

    func flagMessage(_ message: Message) {
        if let index = messages.firstIndex(where: { $0.id == message.id }) {
            var updated = messages[index]
            updated.isFlagged = true
            messages[index] = updated
        }
    }

    /// Recomputes `filteredMessages` from the current inputs. Called by the
    /// Combine pipeline in setupCallbacks whenever messages/filter/query change.
    private func recomputeFilteredMessages() {
        var result = messages

        if let filter = messageFilter {
            result = result.filter { $0.type == filter }
        }

        if !searchQuery.isEmpty {
            result = result.filter {
                $0.content.localizedCaseInsensitiveContains(searchQuery) ||
                $0.agentName.localizedCaseInsensitiveContains(searchQuery)
            }
        }

        filteredMessages = result
    }

    // MARK: - Unified Agent Control Plane

    /// Load codetether-agent runtime sessions (the harvester/agent session store).
    func loadRuntimeSessions(projectId: String? = nil, limit: Int = 50) async {
        do {
            let response = try await client.fetchRuntimeSessions(projectId: projectId, limit: limit)
            runtimeSessions = response.sessions
        } catch {
            print("Failed to load runtime sessions: \(error)")
        }
    }

    /// Load the message history for a single runtime session.
    func loadRuntimeSessionMessages(sessionId: String, limit: Int = 50) async {
        do {
            selectedRuntimeSessionMessages = try await client.fetchRuntimeSessionMessages(sessionId: sessionId, limit: limit)
        } catch {
            print("Failed to load runtime session messages for \(sessionId): \(error)")
        }
    }

    /// Load the classified worker fleet (Rust/Python/Harvester).
    func loadAgentWorkers(search: String? = nil, onlineOnly: Bool = false) async {
        do {
            agentWorkers = try await client.fetchAgentWorkers(search: search, onlineOnly: onlineOnly)
        } catch {
            print("Failed to load agent workers: \(error)")
        }
    }

    /// Load reusable worker provisioning profiles.
    func loadWorkerProfiles(builtinOnly: Bool = false) async {
        do {
            workerProfiles = try await client.fetchWorkerProfiles(builtinOnly: builtinOnly)
        } catch {
            print("Failed to load worker profiles: \(error)")
        }
    }

    /// Convenience: only the Harvester/KubeVirt persistent-workspace workers.
    var harvesterWorkers: [AgentWorker] {
        agentWorkers.filter { $0.isHarvester }
    }

    // MARK: - Sessions

    func loadSessions() async {
        // Best-effort: if a codebase is selected, load sessions for it. Otherwise,
        // leave sessions empty until the Sessions tab selects a codebase.
        guard let codebaseId = selectedSessionsCodebaseId ?? codebases.first?.id else {
            sessions = []
            return
        }
        await loadSessions(for: codebaseId)
    }

    func loadSessions(for codebaseId: String) async {
        selectedSessionsCodebaseId = codebaseId
        do {
            sessions = try await client.fetchSessions(codebaseId: codebaseId)
        } catch {
            print("Failed to load sessions for codebase \(codebaseId): \(error)")
            sessions = []
        }
    }

    func loadSessionMessages(codebaseId: String, sessionId: String, limit: Int = 100) async {
        do {
            sessionMessages = try await client.fetchSessionMessages(codebaseId: codebaseId, sessionId: sessionId, limit: limit)
        } catch {
            print("Failed to load session messages (codebase=\(codebaseId), session=\(sessionId)): \(error)")
            sessionMessages = []
        }
    }

    func sendSessionPrompt(codebaseId: String, sessionId: String, prompt: String, agent: String = "build", model: String? = nil) async -> Bool {
        do {
            return try await client.resumeSession(codebaseId: codebaseId, sessionId: sessionId, prompt: prompt, agent: agent, model: model)
        } catch {
            print("Failed to send session prompt: \(error)")
            return false
        }
    }

    func sendSessionPromptDetailed(
        codebaseId: String,
        sessionId: String,
        prompt: String,
        agent: String = "build",
        model: String? = nil
    ) async -> ResumeSessionResponse? {
        do {
            return try await client.resumeSessionDetailed(
                codebaseId: codebaseId,
                sessionId: sessionId,
                prompt: prompt,
                agent: agent,
                model: model
            )
        } catch {
            print("Failed to send session prompt (detailed): \(error)")
            return nil
        }
    }

    func fetchTask(taskId: String) async -> AgentTask? {
        do {
            return try await client.fetchTask(taskId: taskId)
        } catch {
            print("Failed to fetch task \(taskId): \(error)")
            return nil
        }
    }

    // MARK: - Tasks

    func loadTasks() async {
        do {
            tasks = try await client.fetchTasks()
            taskLoadFailed = false
        } catch {
            taskLoadFailed = true
            print("Failed to load tasks: \(error)")
        }
    }

    @Published private(set) var lastSubmittedTaskId: String?
    func createTask(codebase: Codebase, title: String, description: String, priority: TaskPriority, context: String?, agentType: String = "build", model: String? = nil) async throws {
        let workerName = codebase.workerId.flatMap { id in
            agentWorkers.first { $0.workerId == id }?.name
        }
        let task = try await client.createTask(
            codebaseId: codebase.id,
            title: title,
            description: description,
            priority: priority,
            context: context,
            agentType: agentType,
            targetWorkerId: codebase.workerId,
            model: model,
            targetAgentName: workerName
        )
        tasks.insert(task, at: 0)
        lastSubmittedTaskId = task.id
    }

    /// Creates a new task with the same routing/prompt as a failed or cancelled task,
    /// preserving the original task record for auditability.
    func retryTask(_ task: AgentTask) async throws -> AgentTask {
        guard let codebaseId = task.codebaseId, !codebaseId.isEmpty else {
            throw A2AError.invalidResponse
        }
        let codebase = codebases.first { $0.id == codebaseId }
        let workerId = task.metadata?["target_worker_id"] ?? codebase?.workerId
        let workerName = task.metadata?["target_agent_name"]
            ?? workerId.flatMap { id in agentWorkers.first { $0.workerId == id }?.name }
        let model = task.metadata?["model"]
        let created = try await client.createTask(
            codebaseId: codebaseId,
            title: task.title,
            description: task.description.isEmpty ? task.title : task.description,
            priority: task.priority,
            context: task.metadata?["context"] ?? task.context,
            agentType: task.metadata?["agent_type"] ?? "build",
            targetWorkerId: workerId,
            model: model,
            targetAgentName: workerName,
            resumeSessionId: task.sessionId,
            contextId: task.metadata?["context_id"]
        )
        tasks.insert(created, at: 0)
        lastSubmittedTaskId = created.id
        return created
    }

    func refreshTask(taskId: String) async throws {
        let task = try await client.fetchTask(taskId: taskId)
        guard task.id == taskId else { throw A2AError.invalidResponse }
        if let index = tasks.firstIndex(where: { $0.id == taskId }) {
            tasks[index] = task
        } else {
            tasks.insert(task, at: 0)
        }
    }

    func cancelTask(_ task: AgentTask) async throws {
        try await client.cancelTask(taskId: task.id)
        await loadTasks()
    }

    func followTask(workspace: String, taskID: String, update: ([String]) -> Void) async throws {
        try await client.followTask(workspace: workspace, taskID: taskID, update: update)
    }

    var filteredTasks: [AgentTask] {
        guard let filter = taskFilter else { return tasks }
        return tasks.filter { $0.effectiveStatus == filter }
    }

    // MARK: - Agent Output

    func addOutputEntry(_ entry: OutputEntry, for codebaseId: String) {
        if agentOutputs[codebaseId] == nil {
            agentOutputs[codebaseId] = []
        }

        agentOutputs[codebaseId]?.append(entry)

        // Limit entries
        if let count = agentOutputs[codebaseId]?.count, count > 500 {
            agentOutputs[codebaseId]?.removeFirst()
        }

        // Update stats
        if entry.type == .toolCompleted {
            stats.toolCalls += 1
        }
        if entry.type == .error || entry.type == .toolError {
            stats.errors += 1
        }
        if let tokens = entry.tokens {
            stats.tokens += tokens.input + tokens.output
        }
    }

    func clearOutput(for codebaseId: String) {
        agentOutputs[codebaseId] = []
    }

    var currentOutput: [OutputEntry] {
        guard let codebaseId = selectedCodebaseForOutput else { return [] }
        return agentOutputs[codebaseId] ?? []
    }

    // MARK: - Intervention

    func sendIntervention(agentId: String, message: String) async throws {
        try await client.sendIntervention(agentId: agentId, message: message)
        stats.interventions += 1

        // Add to messages
        let interventionMessage = Message(
            type: .human,
            agentName: "Human Operator",
            content: "Intervention: \(message)",
            metadata: ["intervention": "true"]
        )
        handleNewMessage(interventionMessage)
    }

    // MARK: - Tenant Kill Switch

    func refreshKillSwitch() async {
        guard !killSwitchBusy else { return }
        killSwitchBusy = true
        killSwitchError = nil
        defer { killSwitchBusy = false }
        do {
            killSwitchState = try await client.fetchTenantKillSwitch()
        } catch {
            killSwitchState = nil
            killSwitchError = error.localizedDescription
        }
    }

    func setKillSwitch(enabled: Bool) async {
        guard !killSwitchBusy else { return }
        killSwitchBusy = true
        killSwitchError = nil
        defer { killSwitchBusy = false }
        do {
            killSwitchState = try await client.setTenantKillSwitch(enabled: enabled)
        } catch {
            killSwitchState = nil
            killSwitchError = error.localizedDescription
        }
    }

    // MARK: - Export

    func exportMessages() -> Data? {
        try? JSONEncoder().encode(messages)
    }

    func exportTasks() -> Data? {
        try? JSONEncoder().encode(tasks)
    }
}
