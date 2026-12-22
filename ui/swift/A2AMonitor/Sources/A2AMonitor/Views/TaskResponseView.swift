import SwiftUI

/// Poll the exact server task, rather than guessing from the latest agent message.
struct TaskResponseView: View {
    let taskId: String
    @EnvironmentObject private var viewModel: MonitorViewModel
    @Environment(\.dismiss) private var dismiss
    @State private var activeTaskId: String = ""
    @State private var errorMessage: String?
    @State private var isMutating = false
    @State private var showingCancelConfirmation = false

    private var currentTaskId: String { activeTaskId.isEmpty ? taskId : activeTaskId }
    private var task: AgentTask? { viewModel.tasks.first { $0.id == currentTaskId } }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    Text(task?.title ?? "Task response").font(.title2)
                    Text("Task ID: \(currentTaskId)")
                        .font(.caption).textSelection(.enabled)
                        .accessibilityIdentifier("task.response.id")
                    if let task {
                        let status = task.effectiveStatus
                        HStack(spacing: 12) {
                            Text("Status: \(status.rawValue)")
                                .accessibilityIdentifier("task.response.status")
                            Spacer()
                            if status == .pending || status == .working {
                                Button("Cancel", role: .destructive) {
                                    showingCancelConfirmation = true
                                }
                                .buttonStyle(.bordered)
                                .disabled(isMutating)
                                .accessibilityIdentifier("task.response.cancel")
                            } else if status == .failed || status == .cancelled {
                                Button("Retry") {
                                    Task { await retry(task) }
                                }
                                .buttonStyle(.borderedProminent)
                                .disabled(isMutating)
                                .accessibilityIdentifier("task.response.retry")
                            }
                        }
                        if let workspace = task.codebaseId, !workspace.isEmpty {
                            ProjectBusView(workspace: workspace, taskID: currentTaskId)
                                .id("\(workspace)-\(currentTaskId)")
                        }
                        if let error = task.error, !error.isEmpty {
                            let failure = AgentCallFailure(error)
                            VStack(alignment: .leading, spacing: 8) {
                                Label(failure.title, systemImage: "exclamationmark.triangle.fill")
                                    .font(.headline)
                                    .foregroundStyle(.red)
                                Text(failure.message)
                                    .font(.subheadline)
                                DisclosureGroup("Technical details") {
                                    Text(error)
                                        .font(.caption.monospaced())
                                        .textSelection(.enabled)
                                }
                            }
                            .padding(12)
                            .background(Color.red.opacity(0.12), in: RoundedRectangle(cornerRadius: 12))
                        }
                        if let result = task.result, !result.isEmpty {
                            Text("Result").font(.headline)
                            Text(result).textSelection(.enabled)
                                .accessibilityIdentifier("task.response.body")
                        } else if task.error?.isEmpty != false {
                            Text(status == .pending || status == .working
                                 ? "Waiting for the agent’s response…" : "No result returned.")
                        }
                        if !task.description.isEmpty {
                            DisclosureGroup("Original request") {
                                Text(task.description).textSelection(.enabled)
                            }
                        }
                    }
                    if let errorMessage {
                        Text(errorMessage).foregroundColor(.red)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding()
            }
            .navigationTitle("Task details")
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
                ToolbarItem(placement: .automatic) {
                    Button("Refresh") { Task { await refresh() } }
                }
            }
            .confirmationDialog("Cancel Task", isPresented: $showingCancelConfirmation) {
                Button("Cancel Task", role: .destructive) {
                    if let task { Task { await cancel(task) } }
                }
            } message: {
                Text("Stop this task? This cannot be undone.")
            }
            .task(id: currentTaskId) {
                while !Task.isCancelled {
                    await refresh()
                    if let status = task?.effectiveStatus, [.completed, .failed, .cancelled].contains(status) { break }
                    do { try await Task.sleep(nanoseconds: 2_000_000_000) }
                    catch { break }
                }
            }
        }
    }

    private func refresh() async {
        do {
            try await viewModel.refreshTask(taskId: currentTaskId)
            errorMessage = nil
        } catch { errorMessage = error.localizedDescription }
    }

    private func cancel(_ task: AgentTask) async {
        isMutating = true
        defer { isMutating = false }
        do {
            try await viewModel.cancelTask(task)
            errorMessage = nil
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    private func retry(_ task: AgentTask) async {
        isMutating = true
        defer { isMutating = false }
        do {
            let retried = try await viewModel.retryTask(task)
            activeTaskId = retried.id
            errorMessage = nil
        } catch {
            errorMessage = error.localizedDescription
        }
    }
}

private struct ProjectBusView: View {
    let workspace: String
    let taskID: String
    @EnvironmentObject private var viewModel: MonitorViewModel
    @State private var items: [String] = []
    @State private var state = "Connecting…"
    @State private var attempt = 0

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Label("Project Bus", systemImage: "waveform").font(.headline)
                Spacer()
                Text(state).font(.caption)
            }
            Text(viewModel.codebases.first { $0.id == workspace }?.name ?? workspace)
                .foregroundStyle(.secondary).lineLimit(1)
            ForEach(items, id: \.self) { item in
                Text(item).fontWeight(item == items.first ? .semibold : .regular)
            }
            if state == "Offline" {
                Button("Reconnect") { attempt += 1 }
            } else if items.isEmpty && state == "Connected" {
                Text("No activity received for this task yet.")
            }
        }
        .font(.subheadline)
        .padding()
        .background(.thinMaterial, in: RoundedRectangle(cornerRadius: 12))
        .task(id: attempt) {
            state = "Connecting…"
            do {
                try await viewModel.followTask(workspace: workspace, taskID: taskID) { latest in
                    state = "Connected"
                    items = latest
                }
            } catch is CancellationError { return }
            catch { /* The task record remains available independently. */ }
            if !Task.isCancelled { state = "Offline" }
        }
    }
}
