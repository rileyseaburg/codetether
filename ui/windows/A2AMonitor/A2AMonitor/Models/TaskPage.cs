namespace A2AMonitor.Models;

public sealed class TaskRow(AgentTask task, string? workspaceName = null)
{
    public AgentTask Task => task;
    public string Title => string.IsNullOrWhiteSpace(task.Title) ? task.EffectivePrompt ?? task.Id : task.Title;
    public string Agent => task.AgentName ?? task.MetadataString("target_agent_name") ?? task.WorkerId ?? task.AgentType ?? "—";
    public string Model => task.MetadataString("model_used") ?? task.Model ?? task.MetadataString("model_ref") ?? "—";
    public string Status => (task.Status == "completed" && !string.IsNullOrWhiteSpace(task.Error))
        ? "failed" : task.Status?.ToLowerInvariant() ?? "unknown";
    public string Priority => task.PriorityDisplay.ToLowerInvariant() switch
    {
        "4" => "Urgent", "3" => "High", "2" => "Normal", "1" => "Low", _ => task.PriorityDisplay
    };
    public int Rank => Priority.ToLowerInvariant() switch
    {
        "urgent" => 4, "high" => 3, "normal" => 2, "low" => 1,
        _ => int.TryParse(Priority, out var value) ? value : 0
    };
    public DateTimeOffset? Created { get; } = DateTimeOffset.TryParse(task.CreatedAt, out var date) ? date : null;
    public string LocalTime => Created?.ToLocalTime().ToString("MMM d, HH:mm") ?? "—";
    public string NextStep => Status switch
    {
        "failed" or "error" or "timed_out" => "Review failure",
        _ when !string.IsNullOrWhiteSpace(task.Error) => "Review failure",
        _ when !string.IsNullOrWhiteSpace(task.Result) => "Read result",
        "running" or "working" => "Follow progress",
        "pending" or "queued" or "assigned" => "Awaiting start",
        _ => "View details"
    };
    public string Workspace => string.IsNullOrWhiteSpace(workspaceName) ? task.EffectiveWorkspaceId : workspaceName;
    public string Context => string.IsNullOrWhiteSpace(Workspace) ? NextStep : $"{NextStep} · {Workspace}";
    public string Summary => $"{Title} · {Status} · {Agent} · {Context}";
    public bool Matches(string term) => term.Length == 0 ||
        new[] { Title, task.Id, task.EffectivePrompt, Agent, Model, task.EffectiveSessionId, task.EffectiveWorkspaceId, Workspace, task.Error }
            .Any(value => value?.Contains(term, StringComparison.OrdinalIgnoreCase) == true);
}

public sealed record TaskPage(List<TaskRow> Rows, int Number, int Total, int Pages)
{
    public static TaskPage Create(IEnumerable<AgentTask> source, string term, string status,
        string column, bool descending, int page, int size, IReadOnlyDictionary<string, string>? workspaceNames = null)
    {
        ArgumentOutOfRangeException.ThrowIfNegativeOrZero(size);
        var matches = source.Select(task => new TaskRow(task, workspaceNames?.GetValueOrDefault(task.EffectiveWorkspaceId)))
            .Where(row => (status.Length == 0 || row.Status == status) && row.Matches(term.Trim())).ToList();
        IComparable Key(TaskRow row) => column switch
        {
            "Priority" => row.Rank, "Title" => row.Title, "Agent" => row.Agent,
            "Status" => row.Status, _ => row.Created ?? DateTimeOffset.MinValue
        };
        var sorted = descending ? matches.OrderByDescending(Key) : matches.OrderBy(Key);
        var pages = Math.Max(1, (matches.Count + size - 1) / size);
        page = Math.Clamp(page, 1, pages);
        return new(sorted.ThenBy(row => row.Task.Id, StringComparer.Ordinal)
            .Skip((page - 1) * size).Take(size).ToList(), page, matches.Count, pages);
    }
}
