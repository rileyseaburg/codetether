import SwiftUI

struct AgentWorkspaceView: View {
    @ObservedObject var controller: WorkSessionController
    @EnvironmentObject private var auth: AuthService
    @EnvironmentObject private var monitor: MonitorViewModel
    @State private var showingNewSession = false
    @State private var preferredWorkerId: String?
    @State private var selectedSession: UUID?
    @State private var pendingSession: UUID?

    var body: some View {
        List {
            Section {
                TenantSessionControlCard()
                    .listRowInsets(EdgeInsets(top: 6, leading: 0, bottom: 6, trailing: 0))
                    .listRowBackground(Color.clear)
            }
            Section {
                Button {
                    preferredWorkerId = nil
                    showingNewSession = true
                } label: {
                    Label("New Work Session", systemImage: "plus.bubble.fill")
                        .font(.headline).padding(.vertical, 8)
                }
                .disabled(controller.onlineWorkers.isEmpty)
                .accessibilityIdentifier("agents.newSession")
                Text("Choose an online agent and a project, then tell it what to do. Keep chatting in the same work session.")
                    .font(.subheadline).foregroundStyle(.secondary)
            }
            if let error = controller.errorMessage {
                Section("Connection problem") {
                    Text(error).foregroundStyle(.red)
                    Button("Retry") { Task { await controller.refresh() } }
                }
            }
            Section("Online Agents · \(controller.onlineWorkers.count)") {
                if controller.isRefreshing && controller.workers.isEmpty { ProgressView("Finding agents…") }
                if !controller.isRefreshing && controller.onlineWorkers.isEmpty && controller.errorMessage == nil {
                    Text("No agents are currently online. Pull to refresh.").foregroundStyle(.secondary)
                }
                ForEach(controller.onlineWorkers) { worker in
                    Button {
                        preferredWorkerId = worker.workerId
                        showingNewSession = true
                    } label: {
                        HStack {
                            Image(systemName: worker.isHarvester ? "server.rack" : "desktopcomputer")
                                .foregroundStyle(.cyan)
                            VStack(alignment: .leading, spacing: 4) {
                                Text(worker.name ?? worker.workerId).font(.headline)
                                Text("\(worker.isHarvester ? "Kubernetes harvester" : "Agent") · \(controller.projects(for: worker).count) projects")
                                    .font(.caption).foregroundStyle(.secondary)
                            }
                            Spacer()
                            Label("Online", systemImage: "circle.fill").font(.caption).foregroundStyle(.green)
                            Image(systemName: "chevron.right")
                        }.padding(.vertical, 5)
                    }
                    .accessibilityIdentifier("agents.worker.\(worker.workerId)")
                }
            }
            if !controller.taskOnlyWorkers.isEmpty {
                Section("Task-only workers") {
                    ForEach(controller.taskOnlyWorkers) { worker in
                        Text("\(worker.name ?? worker.workerId) — legacy protocol")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    Text("These workers cannot safely continue conversations. Use an interactive agent above.").font(.caption)
                }
            }
            Section("Your Work Sessions") {
                if controller.sessions.isEmpty {
                    Text("Your sessions will appear here. Tap New Work Session to begin.").foregroundStyle(.secondary)
                }
                ForEach(controller.sessions) { session in
                    Button { selectedSession = session.id } label: {
                        VStack(alignment: .leading, spacing: 4) {
                            Text(session.title).font(.headline).lineLimit(2)
                            Text("\(session.workerName) · \(session.workspaceName)").font(.caption).foregroundStyle(.secondary)
                            Text(session.isRunning ? "Agent is working…" : "Open conversation")
                                .font(.caption).foregroundStyle(session.isRunning ? .orange : .cyan)
                        }.padding(.vertical, 4)
                    }
                    .accessibilityIdentifier("agents.session.\(session.id)")
                }
            }
        }
        .scrollContentBackground(.hidden)
        .navigationTitle("Agents")
        .refreshable { await controller.refresh() }
        .navigationDestination(item: $selectedSession) { id in WorkChatView(controller: controller, sessionId: id) }
        .sheet(isPresented: $showingNewSession, onDismiss: {
            if let pendingSession { selectedSession = pendingSession; self.pendingSession = nil }
        }) {
            NewWorkSessionView(controller: controller, preferredWorkerId: preferredWorkerId) { id in
                pendingSession = id
                showingNewSession = false
            }
        }
        .task(id: auth.currentUser?.userId) {
            controller.configurePersistence(userId: auth.currentUser?.userId, serverURL: monitor.serverURL)
            while !Task.isCancelled {
                await controller.refresh()
                do { try await Task.sleep(nanoseconds: 15_000_000_000) } catch { break }
            }
        }
    }
}

struct NewWorkSessionView: View {
    @ObservedObject var controller: WorkSessionController
    let preferredWorkerId: String?
    let onStarted: (UUID) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var workerId = ""
    @State private var workspaceId = ""
    @State private var prompt = ""
    @State private var model = ""
    @State private var choosingModel = false
    @State private var sending = false
    @State private var error: String?
    private var worker: AgentWorker? {
        if !workerId.isEmpty { return controller.onlineWorkers.first { $0.workerId == workerId } }
        return controller.onlineWorkers.first { $0.workerId == preferredWorkerId }
            ?? controller.onlineWorkers.first
    }
    private var projects: [Codebase] { worker.map(controller.projects(for:)) ?? [] }
    private var project: Codebase? { workspaceId.isEmpty ? projects.first : projects.first { $0.id == workspaceId } }
    private var selectedModel: WorkerModelOption? {
        guard let options = worker?.modelOptions else { return nil }
        let id = model.isEmpty ? WorkerModelOption.preferredID(in: options) : model
        return options.first { $0.id == id }
    }

    var body: some View {
        NavigationStack {
            Form {
                Section("Where should the agent work?") {
                    Picker("Agent", selection: $workerId) {
                        ForEach(controller.onlineWorkers) { item in Text(item.name ?? item.workerId).tag(item.workerId) }
                    }.accessibilityIdentifier("workSession.agent")
                    Picker("Project", selection: Binding(get: { project?.id ?? "" }, set: { workspaceId = $0 })) {
                        ForEach(projects) { project in Text(project.name).tag(project.id) }
                    }.accessibilityIdentifier("workSession.project")
                    if let project {
                        Text(project.path).font(.caption).textSelection(.enabled)
                    } else {
                        Text("This agent has no registered project. Refresh the agent list or register a workspace before starting.")
                            .foregroundStyle(.orange)
                    }
                }
                Section("What do you want to work on?") {
                    Text("This starts the worker's Build mode. It can edit files and automatically commit or push project changes. Check the project path above before starting.")
                        .font(.caption).foregroundStyle(.secondary)
                    TextEditor(text: $prompt).frame(minHeight: 140)
                        .overlay(alignment: .topLeading) {
                            if prompt.isEmpty {
                                Text("Describe what you want the agent to do…").foregroundStyle(.secondary)
                                    .padding(.top, 8).padding(.leading, 5).allowsHitTesting(false)
                            }
                        }
                        .accessibilityIdentifier("workSession.prompt")
                }
                Section("Model") {
                    Button { choosingModel = true } label: {
                        HStack {
                            VStack(alignment: .leading) {
                                Text(selectedModel?.name ?? "Choose a model").foregroundStyle(.primary)
                                Text(selectedModel?.providerName ?? "No models advertised — refresh agents")
                                    .font(.caption).foregroundStyle(.secondary)
                            }
                            Spacer()
                            Image(systemName: "chevron.up.chevron.down")
                        }
                    }
                    .disabled(worker?.modelOptions.isEmpty != false)
                    .accessibilityIdentifier("workSession.model")
                    Text("Tap to search models. No model ID needs to be typed.").font(.caption).foregroundStyle(.secondary)
                }
                if let error { Section { Text(error).foregroundStyle(.red) } }
                Button {
                    guard let worker, let project, let selectedModel else { return }
                    sending = true
                    Task {
                        defer { sending = false }
                        do { onStarted(try await controller.start(worker: worker, workspace: project, prompt: prompt, model: selectedModel.id)) }
                        catch { self.error = error.localizedDescription }
                    }
                } label: {
                    if sending { ProgressView("Starting…") }
                    else { Label("Start Session", systemImage: "paperplane.fill") }
                }
                .disabled(sending || prompt.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || project == nil || selectedModel == nil)
                .accessibilityIdentifier("workSession.start")
            }
            .navigationTitle("New Work Session")
            .sheet(isPresented: $choosingModel) {
                WorkerModelPicker(models: worker?.modelOptions ?? [],
                    selection: Binding(get: { selectedModel?.id ?? "" }, set: { model = $0 }))
            }
            .toolbar { ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() }.disabled(sending) } }
            .onAppear { workerId = preferredWorkerId ?? controller.onlineWorkers.first?.workerId ?? ""; workspaceId = projects.first?.id ?? "" }
            .onChange(of: workerId) { _, _ in
                workspaceId = projects.first?.id ?? ""
                model = WorkerModelOption.preferredID(in: worker?.modelOptions ?? []) ?? ""
            }
        }
    }
}

struct WorkChatView: View {
    @ObservedObject var controller: WorkSessionController
    let sessionId: UUID
    @State private var draft = ""
    @State private var choosingModel = false
    @State private var error: String?
    @State private var sending = false
    private var session: WorkSession? { controller.session(sessionId) }

    var body: some View {
        VStack(spacing: 0) {
            if let session {
                // Instagram-inspired high-contrast conversation header with live model switcher
                HStack(spacing: 12) {
                    ZStack(alignment: .bottomTrailing) {
                        Circle()
                            .fill(
                                LinearGradient(
                                    colors: [.cyan, .indigo],
                                    startPoint: .topLeading,
                                    endPoint: .bottomTrailing
                                )
                            )
                            .frame(width: 40, height: 40)
                            .overlay(
                                Image(systemName: "cpu.fill")
                                    .font(.subheadline.weight(.semibold))
                                    .foregroundStyle(.white)
                            )
                        Circle()
                            .fill(session.isRunning ? Color.orange : Color.green)
                            .frame(width: 12, height: 12)
                            .overlay(Circle().stroke(Color.black, lineWidth: 2))
                    }
                    .accessibilityHidden(true)

                    VStack(alignment: .leading, spacing: 2) {
                        Text(session.workerName)
                            .font(.headline)
                            .foregroundStyle(.white)
                        Text(session.workspacePath)
                            .font(.caption)
                            .foregroundStyle(.white.opacity(0.78))
                            .lineLimit(1)
                            .truncationMode(.middle)
                            .textSelection(.enabled)
                    }

                    Spacer()

                    Button {
                        choosingModel = true
                    } label: {
                        HStack(spacing: 4) {
                            Image(systemName: "sparkles")
                                .font(.caption2)
                            Text(shortModelLabel(session.model))
                                .font(.caption.weight(.semibold))
                                .lineLimit(1)
                        }
                        .foregroundStyle(.white)
                        .padding(.horizontal, 10)
                        .padding(.vertical, 8)
                        .frame(minHeight: 36)
                        .background(Color.white.opacity(0.14), in: Capsule())
                        .overlay(Capsule().stroke(Color.white.opacity(0.22), lineWidth: 1))
                    }
                    .accessibilityLabel("Model: \(session.model ?? "Not selected")")
                    .accessibilityHint("Tap to switch models at any time, including mid-turn")
                    .accessibilityIdentifier("workChat.modelPill")
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 10)
                .background(Color(red: 0.07, green: 0.07, blue: 0.11))

                Divider().background(Color.white.opacity(0.12))

                ScrollViewReader { proxy in
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: 16) {
                            ForEach(session.turns) { turn in
                                VStack(alignment: .leading, spacing: 12) {
                                    // User prompt bubble (right-aligned Instagram DM style)
                                    HStack {
                                        Spacer(minLength: 40)
                                        Text(turn.prompt)
                                            .font(.body)
                                            .foregroundStyle(.white)
                                            .textSelection(.enabled)
                                            .padding(.horizontal, 14)
                                            .padding(.vertical, 10)
                                            .background(
                                                LinearGradient(
                                                    colors: [Color(red: 0.15, green: 0.45, blue: 0.95), Color(red: 0.36, green: 0.28, blue: 0.88)],
                                                    startPoint: .topLeading,
                                                    endPoint: .bottomTrailing
                                                ),
                                                in: RoundedRectangle(cornerRadius: 18, style: .continuous)
                                            )
                                    }

                                    // Live steering instructions sent mid-turn
                                    if let steers = turn.steers, !steers.isEmpty {
                                        ForEach(Array(steers.enumerated()), id: \.offset) { _, steer in
                                            HStack {
                                                Spacer(minLength: 48)
                                                Label(steer, systemImage: "arrow.triangle.turn.up.right.diamond.fill")
                                                    .font(.callout)
                                                    .foregroundStyle(.white)
                                                    .padding(.horizontal, 12)
                                                    .padding(.vertical, 8)
                                                    .background(Color.orange.opacity(0.28), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                                                    .overlay(
                                                        RoundedRectangle(cornerRadius: 14, style: .continuous)
                                                            .stroke(Color.orange.opacity(0.65), lineWidth: 1)
                                                    )
                                            }
                                            .accessibilityLabel("Steering instruction: \(steer)")
                                        }
                                    }

                                    // Agent response card
                                    VStack(alignment: .leading, spacing: 10) {
                                        HStack {
                                            Text(session.workerName)
                                                .font(.caption.weight(.semibold))
                                                .foregroundStyle(.cyan)
                                            Spacer()
                                            if let id = turn.taskId {
                                                Text("Task \(String(id.prefix(8)))")
                                                    .font(.caption2.monospaced())
                                                    .foregroundStyle(.white.opacity(0.68))
                                                    .textSelection(.enabled)
                                            }
                                        }

                                        if let response = turn.response, !response.isEmpty {
                                            Text(response)
                                                .font(.body)
                                                .foregroundStyle(.white)
                                                .textSelection(.enabled)
                                                .accessibilityIdentifier("workChat.response")

                                            #if os(iOS)
                                            let artifacts = ArtifactExtractor.extract(from: response)
                                            if !artifacts.isEmpty {
                                                VStack(spacing: 10) {
                                                    ForEach(artifacts) { artifact in
                                                        LiveArtifactCard(artifact: artifact)
                                                    }
                                                }
                                                .padding(.top, 4)
                                            }
                                            #endif
                                        } else if [.pending, .working].contains(turn.status) {
                                            HStack(spacing: 10) {
                                                ProgressView()
                                                    .tint(.cyan)
                                                Text("Agent is working… You can steer or switch models below.")
                                                    .font(.callout)
                                                    .foregroundStyle(.white.opacity(0.84))
                                            }
                                        }

                                        if let failure = turn.error {
                                            let issue = AgentCallFailure(failure)
                                            VStack(alignment: .leading, spacing: 8) {
                                                Label(issue.title, systemImage: "exclamationmark.triangle.fill")
                                                    .font(.subheadline.weight(.semibold))
                                                    .foregroundStyle(.orange)
                                                Text(issue.message)
                                                    .font(.callout)
                                                    .foregroundStyle(.white.opacity(0.92))
                                                if turn.id == session.turns.last?.id && !session.isRunning {
                                                    HStack(spacing: 12) {
                                                        if issue.canChooseModel {
                                                            Button("Change Model") { choosingModel = true }
                                                                .buttonStyle(.bordered)
                                                        }
                                                        Button("Retry") {
                                                            Task { do { try await controller.retry(sessionId) } catch { self.error = error.localizedDescription } }
                                                        }
                                                        .buttonStyle(.borderedProminent)
                                                        .accessibilityIdentifier("workChat.retry")
                                                    }
                                                }
                                                DisclosureGroup("Technical details") {
                                                    Text(failure)
                                                        .font(.caption)
                                                        .foregroundStyle(.white.opacity(0.8))
                                                        .textSelection(.enabled)
                                                }
                                                .foregroundStyle(.white.opacity(0.84))
                                            }
                                            .accessibilityIdentifier("workChat.failure")
                                        }
                                    }
                                    .padding(14)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .background(Color(red: 0.10, green: 0.10, blue: 0.15), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                                    .overlay(
                                        RoundedRectangle(cornerRadius: 16, style: .continuous)
                                            .stroke(Color.white.opacity(0.14), lineWidth: 1)
                                    )
                                }
                                .id(turn.id)
                            }
                        }
                        .padding(16)
                    }
                    .onChange(of: session.turns.count) { _, _ in
                        if let id = session.turns.last?.id {
                            proxy.scrollTo(id, anchor: .bottom)
                        }
                    }
                }

                if let error {
                    Text(error)
                        .font(.caption.weight(.medium))
                        .foregroundStyle(Color(red: 1.0, green: 0.48, blue: 0.48))
                        .padding(.horizontal, 16)
                        .padding(.vertical, 6)
                }

                // Always-active composer (supports live steering while agent is working)
                HStack(alignment: .bottom, spacing: 10) {
                    if session.isRunning {
                        Button {
                            Task {
                                do { try await controller.stop(sessionId) }
                                catch { self.error = error.localizedDescription }
                            }
                        } label: {
                            Image(systemName: "stop.circle.fill")
                                .font(.title2)
                                .foregroundStyle(.red)
                                .frame(minWidth: 44, minHeight: 44)
                        }
                        .accessibilityLabel("Stop agent")
                        .accessibilityHint("Cancels the active task")
                    }

                    TextField(
                        session.isRunning ? "Steer this agent…" : "Message this agent…",
                        text: $draft,
                        axis: .vertical
                    )
                    .lineLimit(1...6)
                    .padding(.horizontal, 14)
                    .padding(.vertical, 10)
                    .background(Color.white.opacity(0.12), in: RoundedRectangle(cornerRadius: 20, style: .continuous))
                    .foregroundStyle(.white)
                    .accessibilityIdentifier("workChat.message")

                    Button {
                        let textToSend = draft
                        sending = true
                        Task {
                            defer { sending = false }
                            do {
                                if session.isRunning {
                                    try await controller.steer(textToSend, to: sessionId)
                                } else {
                                    try await controller.send(textToSend, to: sessionId)
                                }
                                draft = ""
                                error = nil
                            } catch {
                                self.error = error.localizedDescription
                            }
                        }
                    } label: {
                        Image(systemName: session.isRunning ? "paperplane.circle.fill" : "arrow.up.circle.fill")
                            .font(.title)
                            .foregroundStyle(session.isRunning ? .orange : .cyan)
                            .frame(minWidth: 44, minHeight: 44)
                    }
                    .disabled(sending || session.model == nil || draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    .accessibilityLabel(session.isRunning ? "Send steering instruction" : "Send message")
                    .accessibilityIdentifier("workChat.send")
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 10)
                .background(Color(red: 0.07, green: 0.07, blue: 0.11))
            }
        }
        .navigationTitle("Work Session")
        .toolbar {
            Button("Model", systemImage: "slider.horizontal.3") { choosingModel = true }
                .accessibilityLabel("Choose model")
                .accessibilityIdentifier("workChat.chooseModel")
        }
        .sheet(isPresented: $choosingModel) {
            WorkerModelPicker(models: controller.models(for: sessionId), selection: Binding(
                get: { session?.model ?? "" },
                set: { value in
                    do {
                        try controller.selectModel(value, for: sessionId, allowWhileRunning: true)
                    } catch {
                        self.error = error.localizedDescription
                    }
                }))
                .task { await controller.refresh() }
        }
        .task(id: session?.currentTaskId) {
            while !Task.isCancelled && session?.isRunning == true {
                do { try await controller.poll(sessionId); error = nil; try await Task.sleep(nanoseconds: 2_000_000_000) }
                catch is CancellationError { break }
                catch { self.error = error.localizedDescription; do { try await Task.sleep(nanoseconds: 5_000_000_000) } catch { break } }
            }
        }
    }

    private func shortModelLabel(_ model: String?) -> String {
        guard let model, !model.isEmpty else { return "Model" }
        let parts = model.split(separator: "/")
        return String(parts.last ?? Substring(model))
    }
}