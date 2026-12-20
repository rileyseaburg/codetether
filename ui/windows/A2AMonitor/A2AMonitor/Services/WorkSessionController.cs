using System.Collections.ObjectModel;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using A2AMonitor.Models;
using CommunityToolkit.Mvvm.ComponentModel;

namespace A2AMonitor.Services;

/// <summary>
/// Unified session, task, worker, and activity state synchronized across Web, iOS, and Windows.
/// Merges server-side /v1/agent/tasks + /v1/agent/runtime/sessions with local disk persistence.
/// </summary>
public sealed partial class WorkSessionController : ObservableObject
{
    private readonly A2AClient _client;
    private readonly AuthService _auth;
    private string? _storagePath;
    private string? _persistenceIdentity;

    public ObservableCollection<AgentWorker> Workers { get; } = [];
    public ObservableCollection<AgentWorker> OnlineSessionWorkers { get; } = [];
    public ObservableCollection<Codebase> Workspaces { get; } = [];
    public ObservableCollection<WorkSession> Sessions { get; } = [];
    public ObservableCollection<AgentTask> Tasks { get; } = [];
    public ObservableCollection<MonitorMessage> ActivityMessages { get; } = [];

    [ObservableProperty] private bool _isRefreshing;
    [ObservableProperty] private bool _isStreamConnected;
    [ObservableProperty] private string? _errorMessage;

    public WorkSessionController(A2AClient client, AuthService auth)
    {
        _client = client;
        _auth = auth;
    }

    public void ConfigurePersistence()
    {
        var effectiveUser = _auth.CurrentUser?.UserId;
        var identity = $"{_auth.BaseUrl}|{(string.IsNullOrWhiteSpace(effectiveUser) ? "guest" : effectiveUser)}";
        if (_persistenceIdentity == identity) return;

        _persistenceIdentity = identity;
        Sessions.Clear();

        var dir = Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
            "A2AMonitor",
            "WorkSessions");
        Directory.CreateDirectory(dir);
        var digest = Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(identity))).ToLowerInvariant();
        _storagePath = Path.Combine(dir, $"{digest}.json");

        if (File.Exists(_storagePath))
        {
            try
            {
                var loaded = JsonSerializer.Deserialize<List<WorkSession>>(File.ReadAllText(_storagePath));
                if (loaded is not null)
                {
                    foreach (var s in loaded) Sessions.Add(s);
                }
            }
            catch (Exception ex)
            {
                ErrorMessage = $"Could not restore saved sessions: {ex.Message}";
            }
        }
    }

    public IReadOnlyList<Codebase> ProjectsFor(AgentWorker worker)
    {
        static string Normalize(string p) => p.TrimEnd('/');
        var advertised = new HashSet<string>(worker.Workspaces.Select(Normalize), StringComparer.OrdinalIgnoreCase);

        return Workspaces
            .Where(project =>
                !string.IsNullOrWhiteSpace(project.WorkerId)
                    ? project.WorkerId == worker.WorkerId
                    : !string.IsNullOrWhiteSpace(project.Path) && advertised.Contains(Normalize(project.Path)))
            .OrderBy(p => p.Name, StringComparer.OrdinalIgnoreCase)
            .ToList();
    }

    public async Task RefreshAllAsync(CancellationToken ct = default)
    {
        if (IsRefreshing) return;
        IsRefreshing = true;
        try
        {
            ConfigurePersistence();

            var workersTask = _client.FetchAgentWorkersAsync(onlineOnly: false, ct);
            var workspacesTask = _client.FetchCodebasesAsync(ct);
            var tasksTask = _client.FetchTasksAsync(ct);
            var messagesTask = _client.FetchMessagesAsync(100, ct);

            await Task.WhenAll(workersTask, workspacesTask, tasksTask, messagesTask);

            Workers.Clear();
            OnlineSessionWorkers.Clear();
            foreach (var w in workersTask.Result)
            {
                Workers.Add(w);
                if (w.IsOnline && w.SupportsWorkSessions)
                    OnlineSessionWorkers.Add(w);
            }

            Workspaces.Clear();
            foreach (var ws in workspacesTask.Result) Workspaces.Add(ws);

            Tasks.Clear();
            foreach (var t in tasksTask.Result) Tasks.Add(t);

            ActivityMessages.Clear();
            foreach (var m in messagesTask.Result) ActivityMessages.Add(m);

            MergeServerTasksIntoSessions(tasksTask.Result);
            ErrorMessage = null;
        }
        catch (Exception ex)
        {
            ErrorMessage = ex.Message;
        }
        finally
        {
            IsRefreshing = false;
        }
    }

    /// <summary>
    /// Ensures tasks/sessions started from Web or iOS automatically appear in Windows Work Sessions.
    /// </summary>
    private void MergeServerTasksIntoSessions(IReadOnlyList<AgentTask> serverTasks)
    {
        var changed = false;
        foreach (var task in serverTasks.Take(40))
        {
            var remoteSessionId = task.EffectiveSessionId;
            var contextId = task.MetadataString("context_id");
            var existing = Sessions.FirstOrDefault(s =>
                s.Turns.Any(t => t.TaskId == task.Id) ||
                (!string.IsNullOrEmpty(remoteSessionId) && s.RemoteSessionId == remoteSessionId) ||
                (!string.IsNullOrEmpty(contextId) && s.ContextId == contextId));

            if (existing is not null)
            {
                var turn = existing.Turns.FirstOrDefault(t => t.TaskId == task.Id);
                if (turn is not null)
                {
                    var hasError = !string.IsNullOrWhiteSpace(task.Error);
                    turn.Status = task.Status == "completed" && hasError ? "failed" : task.Status;
                    turn.Response = task.Result ?? turn.Response;
                    turn.Error = task.Error ?? turn.Error;
                    if (!string.IsNullOrEmpty(remoteSessionId)) existing.RemoteSessionId = remoteSessionId;
                    changed = true;
                }
                continue;
            }

            // Synthesize a synced WorkSession for tasks created on Web/iOS
            var workerId = task.MetadataString("target_worker_id") ?? string.Empty;
            var workerName = task.MetadataString("target_agent_name")
                ?? Workers.FirstOrDefault(w => w.WorkerId == workerId)?.DisplayName
                ?? "A2A Agent";
            var ws = Workspaces.FirstOrDefault(w => w.Id == task.EffectiveWorkspaceId);

            var synced = new WorkSession
            {
                WorkerId = workerId,
                WorkerName = workerName,
                WorkspaceId = task.EffectiveWorkspaceId,
                WorkspaceName = ws?.Name ?? task.EffectiveWorkspaceId,
                WorkspacePath = ws?.Path ?? string.Empty,
                Model = task.Model,
                Title = string.IsNullOrWhiteSpace(task.Title) ? task.EffectivePrompt : task.Title,
                RemoteSessionId = remoteSessionId,
                ExternalContextId = contextId,
                Turns =
                [
                    new WorkTurn
                    {
                        Prompt = task.EffectivePrompt,
                        TaskId = task.Id,
                        Status = task.Status == "completed" && !string.IsNullOrWhiteSpace(task.Error) ? "failed" : task.Status,
                        Response = task.Result,
                        Error = task.Error
                    }
                ]
            };
            Sessions.Add(synced);
            changed = true;
        }

        if (changed) Persist();
    }

    public async Task<WorkSession> StartSessionAsync(AgentWorker worker, Codebase workspace, string prompt, string model, CancellationToken ct = default)
    {
        var text = prompt.Trim();
        if (string.IsNullOrWhiteSpace(text)) throw new InvalidOperationException("Enter a prompt for the agent.");
        if (string.IsNullOrWhiteSpace(model)) throw new InvalidOperationException("Choose a model before starting.");

        var session = new WorkSession
        {
            WorkerId = worker.WorkerId,
            WorkerName = worker.DisplayName,
            WorkspaceId = workspace.Id,
            WorkspaceName = workspace.Name,
            WorkspacePath = workspace.Path,
            Model = model,
            Title = text.Length > 70 ? text[..70] : text
        };

        Sessions.Insert(0, session);
        try
        {
            await SendTurnAsync(session, text, ct);
            return session;
        }
        catch
        {
            Sessions.Remove(session);
            Persist();
            throw;
        }
    }

    public async Task SendTurnAsync(WorkSession session, string prompt, CancellationToken ct = default)
    {
        var text = prompt.Trim();
        if (string.IsNullOrWhiteSpace(text)) throw new InvalidOperationException("Enter a message for the agent.");
        if (string.IsNullOrWhiteSpace(session.Model)) throw new InvalidOperationException("Choose a model before sending.");

        if (session.IsRunning)
        {
            await SteerAsync(session, text, ct);
            return;
        }

        var turn = new WorkTurn { Prompt = text, Status = "pending" };
        var resumeId = session.Turns.Count == 0 ? null : (session.RemoteSessionId ?? session.ContextId);
        session.Turns.Add(turn);

        try
        {
            var created = await _client.CreateTaskAsync(
                session.WorkspaceId,
                session.Title,
                text,
                session.WorkerId,
                session.WorkerName,
                session.Model!,
                session.ContextId,
                resumeId,
                ct);

            turn.TaskId = created.Id;
            turn.Status = created.Status;
            if (!string.IsNullOrWhiteSpace(created.EffectiveSessionId))
                session.RemoteSessionId = created.EffectiveSessionId;
            Persist();
        }
        catch
        {
            session.Turns.Remove(turn);
            throw;
        }
    }

    /// <summary>
    /// Live mid-turn steering while the agent is actively working.
    /// </summary>
    public async Task SteerAsync(WorkSession session, string instruction, CancellationToken ct = default)
    {
        var text = instruction.Trim();
        if (string.IsNullOrWhiteSpace(text)) return;

        var activeTurn = session.Turns.LastOrDefault();
        if (activeTurn is not null)
        {
            activeTurn.Steers.Add(text);
            Persist();
        }

        try
        {
            await _client.SendInterventionAsync(session.WorkerId, text, ct);
        }
        catch
        {
            if (!string.IsNullOrWhiteSpace(session.WorkspaceId))
                await _client.SendAgentMessageAsync(session.WorkspaceId, text, ct);
        }
    }

    /// <summary>
    /// Switch the model on a session at any time (including mid-turn / mid-steer).
    /// </summary>
    public void SelectModel(WorkSession session, string modelId)
    {
        session.Model = modelId;
        Persist();
    }

    public async Task PollSessionAsync(WorkSession session, CancellationToken ct = default)
    {
        var taskId = session.CurrentTaskId;
        if (string.IsNullOrWhiteSpace(taskId)) return;

        var task = await _client.FetchTaskAsync(taskId, ct);
        var turn = session.Turns.FirstOrDefault(t => t.TaskId == taskId);
        if (turn is null) return;

        if (!string.IsNullOrWhiteSpace(task.EffectiveSessionId))
            session.RemoteSessionId = task.EffectiveSessionId;

        var hasError = !string.IsNullOrWhiteSpace(task.Error);
        turn.Status = task.Status == "completed" && hasError ? "failed" : task.Status;
        turn.Response = task.Result;
        turn.Error = task.Error;
        Persist();
    }

    public async Task StopSessionAsync(WorkSession session, CancellationToken ct = default)
    {
        if (string.IsNullOrWhiteSpace(session.CurrentTaskId)) return;
        await _client.CancelTaskAsync(session.CurrentTaskId, ct);
        await PollSessionAsync(session, ct);
    }

    public async Task RetryLastTurnAsync(WorkSession session, CancellationToken ct = default)
    {
        var last = session.Turns.LastOrDefault();
        if (last is null) return;
        await SendTurnAsync(session, last.Prompt, ct);
    }

    public IReadOnlyList<WorkerModelOption> ModelsFor(WorkSession session)
        => Workers.FirstOrDefault(w => w.WorkerId == session.WorkerId)?.ModelOptions ?? [];

    private void Persist()
    {
        if (string.IsNullOrWhiteSpace(_storagePath)) return;
        try
        {
            var json = JsonSerializer.Serialize(Sessions.ToList());
            var tmp = _storagePath + ".tmp";
            File.WriteAllText(tmp, json);
            File.Move(tmp, _storagePath, overwrite: true);
        }
        catch { /* Non-fatal disk persistence warning */ }
    }
}
