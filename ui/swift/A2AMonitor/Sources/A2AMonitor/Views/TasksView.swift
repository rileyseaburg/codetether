import SwiftUI

/// Tasks View - Manage task queue for agents
struct TasksView: View {
    @EnvironmentObject var viewModel: MonitorViewModel
    @State private var showingCreateSheet = false
    @State private var errorMessage: String?
    @State private var showingError = false
    @State private var showingCopyConfirmation = false
    @State private var isPerformingAction = false
    @State private var showingCancelConfirmation = false
    @State private var taskToCancel: AgentTask?
    @State private var taskToInspect: AgentTask?
    
    @State private var search = ""

    private func project(_ task: AgentTask) -> String {
        guard let id = task.codebaseId else { return "No workspace" }
        return viewModel.codebases.first { $0.id == id }?.name ?? id
    }

    private var matches: [AgentTask] {
        let term = search.trimmingCharacters(in: .whitespacesAndNewlines)
        return viewModel.filteredTasks.filter { task in
            term.isEmpty || [task.title, task.id, project(task), task.codebaseId ?? "", task.description]
                .contains { $0.localizedCaseInsensitiveContains(term) }
        }
    }
    
    var body: some View {
        VStack(spacing: 0) {
            // Top bar with filters
            VStack(spacing: 12) {
                HStack {
                    Text("\(matches.count) of \(viewModel.tasks.count) tasks")
                        .font(.headline)
                        .foregroundColor(Color.liquidGlass.textPrimary)
                    
                    Spacer()
                    
                    GlassButton("Create Task", icon: "plus", style: .primary) {
                        showingCreateSheet = true
                    }
                    .accessibilityIdentifier("tasks.create")
                }
                
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 8) {
                        FilterChip(title: "All", isSelected: viewModel.taskFilter == nil) {
                            viewModel.taskFilter = nil
                        }
                        ForEach(TaskStatus.allCases, id: \.self) { status in
                            let count = viewModel.tasks.filter { $0.effectiveStatus == status }.count
                            FilterChip(title: "\(status.rawValue.capitalized) · \(count)", isSelected: viewModel.taskFilter == status) {
                                viewModel.taskFilter = status
                            }
                        }
                    }
                }
            }
            .padding()
            .background(.ultraThinMaterial)
            
            // Tasks list
            ScrollView {
                LazyVStack(spacing: 16) {
                    if viewModel.taskLoadFailed {
                        Text("Couldn’t refresh tasks. Pull to retry or use Refresh.")
                            .foregroundStyle(.orange)
                    }
                    if viewModel.isLoading && viewModel.tasks.isEmpty {
                        ProgressView("Loading tasks…")
                    } else if matches.isEmpty && !viewModel.tasks.isEmpty {
                        EmptyStateView(
                            icon: "magnifyingglass", title: "No matching tasks",
                            message: "Try a different workspace, title or status.",
                            action: { search = ""; viewModel.taskFilter = nil },
                            actionTitle: "Clear filters"
                        )
                    } else if viewModel.tasks.isEmpty && !viewModel.taskLoadFailed {
                        EmptyStateView(
                            icon: "checklist",
                            title: "No tasks yet",
                            message: "Choose a workspace and describe the work for an agent.",
                            action: { showingCreateSheet = true },
                            actionTitle: "Create New Task"
                        )
                        .padding(.top, 60)
                    } else {
                        ForEach(matches) { task in
                            taskCard(for: task)
                        }
                    }
                }
                .padding()
            }
            .refreshable {
                await viewModel.refreshData()
            }
        }
        .background(Color.clear)
        .navigationTitle("Tasks")
        .searchable(text: $search, prompt: "Search tasks, IDs or workspaces")
        .task {
            if viewModel.tasks.isEmpty || viewModel.codebases.isEmpty {
                await viewModel.refreshData()
            }
            if viewModel.agentWorkers.isEmpty {
                await viewModel.loadAgentWorkers()
            }
        }
        .toolbar {
            ToolbarItem(placement: .automatic) {
                Button {
                    Task {
                        await viewModel.loadTasks()
                    }
                } label: {
                    Image(systemName: "arrow.clockwise")
                        .accessibilityLabel("Refresh tasks")
                }
            }
        }
        .sheet(isPresented: $showingCreateSheet) {
            CreateTaskSheet()
        }
        .sheet(item: $taskToInspect) { task in
            TaskResponseView(taskId: task.id)
        }
        .alert("Error", isPresented: $showingError) {
            Button("OK", role: .cancel) { }
        } message: {
            Text(errorMessage ?? "An unknown error occurred")
        }
        .alert("Copied", isPresented: $showingCopyConfirmation) {
            Button("OK", role: .cancel) { }
        } message: {
            Text("Task ID copied to clipboard")
        }
        .confirmationDialog("Cancel Task", isPresented: $showingCancelConfirmation, presenting: taskToCancel) { task in
            Button("Cancel Task", role: .destructive) {
                Task {
                    isPerformingAction = true
                    do {
                        try await viewModel.cancelTask(task)
                    } catch {
                        errorMessage = error.localizedDescription
                        showingError = true
                    }
                    isPerformingAction = false
                }
            }
        } message: { task in
            Text("Are you sure you want to cancel \"\(task.title)\"? This cannot be undone.")
        }
        .overlay {
            if isPerformingAction {
                Color.black.opacity(0.3)
                    .ignoresSafeArea()
                    .overlay {
                        ProgressView()
                            .scaleEffect(1.5)
                            .tint(.white)
                    }
            }
        }
    }
    
    func copyTaskId(_ id: String) {
        #if os(macOS)
        let pasteboard = NSPasteboard.general
        pasteboard.clearContents()
        pasteboard.setString(id, forType: .string)
        #else
        UIPasteboard.general.string = id
        #endif
        showingCopyConfirmation = true
    }
    
    // MARK: - Subviews
    
    @ViewBuilder
    private func taskCard(for task: AgentTask) -> some View {
        let canCancel = task.effectiveStatus == .pending || task.effectiveStatus == .working
        
        TaskCard(
            task: task,
            project: project(task),
            inspect: { taskToInspect = task },
            onCancel: canCancel ? { confirmCancelTask(task) } : nil
        )
        .accessibilityIdentifier("tasks.card.\(task.id)")
        .contextMenu {
            if canCancel {
                Button(role: .destructive) {
                    confirmCancelTask(task)
                } label: {
                    Label("Cancel Task", systemImage: "xmark.circle")
                }
            }
            
            Button {
                copyTaskId(task.id)
            } label: {
                Label("Copy ID", systemImage: "doc.on.doc")
            }
        }
    }
    
    private func confirmCancelTask(_ task: AgentTask) {
        taskToCancel = task
        showingCancelConfirmation = true
    }
}

// MARK: - Create Task Sheet

struct CreateTaskSheet: View {
    @EnvironmentObject var viewModel: MonitorViewModel
    @Environment(\.dismiss) var dismiss
    
    @State private var selectedCodebaseId: String = ""
    @State private var title = ""
    @State private var description = ""
    @State private var priority: TaskPriority = .normal
    @State private var context = ""
    @State private var isLoading = false
    @State private var errorMessage: String?
    @State private var selectedAgentType: String = "build"
    @State private var selectedModel = ""
    @State private var showingModelPicker = false

    private var selectedCodebase: Codebase? {
        viewModel.codebases.first { $0.id == selectedCodebaseId }
    }

    private var availableModels: [WorkerModelOption] {
        guard let workerId = selectedCodebase?.workerId,
              let worker = viewModel.agentWorkers.first(where: { $0.workerId == workerId }) else {
            return []
        }
        return worker.modelOptions
    }

    private var selectedModelLabel: String {
        if let option = availableModels.first(where: { $0.id == selectedModel }) {
            return "\(option.name) (\(option.providerName))"
        }
        return selectedModel.isEmpty ? "Choose advertised model…" : selectedModel
    }
    
    var body: some View {
        NavigationStack {
            ZStack {
                LiquidGradientBackground()
                
                ScrollView {
                    VStack(spacing: 24) {
                        // Header
                        VStack(spacing: 8) {
                            Image(systemName: "checklist")
                                .font(.system(size: 50))
                                .foregroundColor(Color.liquidGlass.primary)
                            
                            Text("Create Task")
                                .font(.title)
                                .fontWeight(.bold)
                                .foregroundColor(Color.liquidGlass.textPrimary)
                        }
                        .padding(.top, 20)
                        
                        // Agent selection
                        VStack(alignment: .leading, spacing: 8) {
                            Text("Assign to Agent")
                                .font(.subheadline)
                                .fontWeight(.semibold)
                                .foregroundColor(Color.liquidGlass.textSecondary)
                            
                            Picker("Agent", selection: $selectedCodebaseId) {
                                Text("Select Agent...").tag("")
                                ForEach(viewModel.codebases) { codebase in
                                    HStack {
                                        StatusIndicator(status: codebase.status, showLabel: false, size: 8)
                                        Text(codebase.name)
                                        if codebase.status == .watching {
                                            Image(systemName: "eye.fill")
                                                .font(.caption2)
                                        }
                                    }
                                    .tag(codebase.id)
                                }
                            }
                            .pickerStyle(.menu)
                            .accessibilityIdentifier("tasks.workspace")
                            .padding(12)
                            .background(Color.white.opacity(0.1))
                            .clipShape(RoundedRectangle(cornerRadius: 12))
                        }
                        .padding(.horizontal)
                        
                        // Title
                        GlassTextField(
                            title: "Task Title",
                            placeholder: "e.g., Add user authentication",
                            text: $title
                        )
                        .accessibilityIdentifier("tasks.title")
                        .padding(.horizontal)
                        
                        // Description
                        GlassTextField(
                            title: "Description",
                            placeholder: "Describe what you want the agent to do...",
                            text: $description,
                            isMultiline: true
                        )
                        .accessibilityIdentifier("tasks.prompt")
                        .padding(.horizontal)
                        
                        // Priority
                        VStack(alignment: .leading, spacing: 8) {
                            Text("Priority")
                                .font(.subheadline)
                                .fontWeight(.semibold)
                                .foregroundColor(Color.liquidGlass.textSecondary)
                            
                            HStack(spacing: 12) {
                                ForEach(TaskPriority.allCases, id: \.self) { p in
                                    PriorityButton(
                                        priority: p,
                                        isSelected: priority == p
                                    ) {
                                        priority = p
                                    }
                                }
                            }
                        }
                        .padding(.horizontal)
                        
                        // Agent Type
                        VStack(alignment: .leading, spacing: 8) {
                            Text("Agent Type")
                                .font(.subheadline)
                                .fontWeight(.semibold)
                                .foregroundColor(Color.liquidGlass.textSecondary)

                            Picker("Agent Type", selection: $selectedAgentType) {
                                Text("Build").tag("build")
                                Text("Plan").tag("plan")
                                Text("General").tag("general")
                                Text("Explore").tag("explore")
                            }
                            .pickerStyle(.segmented)
                        }
                        .padding(.horizontal)

                        // Model Picker (uses advertised worker models per APP_API_CONTRACT)
                        VStack(alignment: .leading, spacing: 8) {
                            Text("Model")
                                .font(.subheadline)
                                .fontWeight(.semibold)
                                .foregroundColor(Color.liquidGlass.textSecondary)

                            if !availableModels.isEmpty {
                                Button {
                                    showingModelPicker = true
                                } label: {
                                    HStack {
                                        Text(selectedModelLabel)
                                            .foregroundColor(selectedModel.isEmpty ? .white.opacity(0.6) : .white)
                                            .lineLimit(1)
                                        Spacer()
                                        Image(systemName: "chevron.right")
                                            .font(.caption)
                                            .foregroundColor(.white.opacity(0.6))
                                    }
                                    .padding(14)
                                    .background(Color.white.opacity(0.1))
                                    .clipShape(RoundedRectangle(cornerRadius: 12))
                                }
                                .buttonStyle(.plain)
                                .accessibilityIdentifier("tasks.model")
                            } else {
                                GlassTextField(
                                    title: "Model (Optional)",
                                    placeholder: "provider/model (no advertised worker models loaded)",
                                    text: $selectedModel
                                )
                                .accessibilityIdentifier("tasks.model")
                            }
                        }
                        .padding(.horizontal)

                        // Context
                        GlassTextField(
                            title: "Additional Context (Optional)",
                            placeholder: "Any additional files, requirements, or context...",
                            text: $context,
                            isMultiline: true
                        )
                        .padding(.horizontal)
                        
                        if let error = errorMessage {
                            Text(error)
                                .font(.caption)
                                .foregroundColor(Color.liquidGlass.error)
                        }
                        
                        // Actions
                        HStack(spacing: 16) {
                            GlassButton("Cancel", style: .secondary) {
                                dismiss()
                            }
                            
                            GlassButton("Create Task", icon: "plus", style: .primary) {
                                createTask()
                            }
                            .disabled(selectedCodebaseId.isEmpty || title.isEmpty || description.isEmpty || isLoading)
                            .accessibilityIdentifier("tasks.submit")
                        }
                        .padding()
                    }
                }
            }
            #if os(iOS)
            .navigationBarTitleDisplayModeInline()
            #endif
            .onChange(of: selectedCodebaseId) { _, _ in
                if let preferred = WorkerModelOption.preferredID(in: availableModels) {
                    selectedModel = preferred
                }
            }
            .sheet(isPresented: $showingModelPicker) {
                WorkerModelPicker(models: availableModels, selection: $selectedModel)
            }
            .task {
                if viewModel.agentWorkers.isEmpty {
                    await viewModel.loadAgentWorkers()
                }
            }
        }
    }
    
    func createTask() {
        guard let codebase = viewModel.codebases.first(where: { $0.id == selectedCodebaseId }) else {
            errorMessage = "Please select a valid agent"
            return
        }
        
        isLoading = true
        errorMessage = nil
        
        Task {
            do {
                try await viewModel.createTask(
                    codebase: codebase,
                    title: title,
                    description: description,
                    priority: priority,
                    context: context.isEmpty ? nil : context,
                    agentType: selectedAgentType,
                    model: selectedModel.trimmingCharacters(in: .whitespacesAndNewlines)
                )
                dismiss()
            } catch {
                errorMessage = error.localizedDescription
            }
            isLoading = false
        }
    }
}

// MARK: - Priority Button

struct PriorityButton: View {
    let priority: TaskPriority
    let isSelected: Bool
    let action: () -> Void
    
    var color: Color {
        switch priority {
        case .low: return Color.liquidGlass.success
        case .normal: return Color.liquidGlass.warning
        case .high: return .orange
        case .urgent: return Color.liquidGlass.error
        }
    }
    
    var icon: String {
        switch priority {
        case .low: return "arrow.down"
        case .normal: return "minus"
        case .high: return "arrow.up"
        case .urgent: return "exclamationmark"
        }
    }
    
    var body: some View {
        Button(action: action) {
            VStack(spacing: 4) {
                Image(systemName: icon)
                    .font(.caption)
                Text(priority.label)
                    .font(.caption2)
            }
            .foregroundColor(isSelected ? .white : color)
            .frame(maxWidth: .infinity)
            .padding(.vertical, 12)
            .background(
                RoundedRectangle(cornerRadius: 12)
                    .fill(isSelected ? color : Color.white.opacity(0.1))
            )
            .overlay(
                RoundedRectangle(cornerRadius: 12)
                    .stroke(color.opacity(isSelected ? 0 : 0.5), lineWidth: 1)
            )
        }
        .buttonStyle(.plain)
    }
}

// MARK: - Preview

#Preview {
    NavigationStack {
        TasksView()
            .environmentObject(MonitorViewModel())
            .background(LiquidGradientBackground())
    }
}
