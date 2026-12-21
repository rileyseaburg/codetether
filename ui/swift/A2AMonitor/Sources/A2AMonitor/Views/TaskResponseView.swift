import SwiftUI

/// Poll the exact server task, rather than guessing from the latest agent message.
struct TaskResponseView: View {
    let taskId: String
    @EnvironmentObject private var viewModel: MonitorViewModel
    @Environment(\.dismiss) private var dismiss
    @State private var errorMessage: String?

    private var task: AgentTask? { viewModel.tasks.first { $0.id == taskId } }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    Text(task?.title ?? "Task response").font(.title2)
                    Text("Task ID: \(taskId)")
                        .font(.caption).textSelection(.enabled)
                        .accessibilityIdentifier("task.response.id")
                    if let task {
                        Text("Status: \(task.status.rawValue)")
                            .accessibilityIdentifier("task.response.status")
                        if let workspace = task.codebaseId, !workspace.isEmpty {
                            ProjectBusView(workspace: workspace, taskID: taskId)
                                .id(workspace)
                        }
                        if let error = task.error, !error.isEmpty {
                            Label("Review failure", systemImage: "exclamationmark.triangle")
                                .foregroundStyle(.red)
                            Text(error).textSelection(.enabled)
                        }
                        if let result = task.result, !result.isEmpty {
                            Text("Result").font(.headline)
                            Text(result).textSelection(.enabled)
                                .accessibilityIdentifier("task.response.body")
                        } else if task.error?.isEmpty != false {
                            Text(task.status == .pending || task.status == .working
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
            .task(id: taskId) {
                while !Task.isCancelled {
                    await refresh()
                    if let status = task?.status, [.completed, .failed, .cancelled].contains(status) { break }
                    do { try await Task.sleep(nanoseconds: 2_000_000_000) }
                    catch { break }
                }
            }
        }
    }

    private func refresh() async {
        do {
            try await viewModel.refreshTask(taskId: taskId)
            errorMessage = nil
        } catch { errorMessage = error.localizedDescription }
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
