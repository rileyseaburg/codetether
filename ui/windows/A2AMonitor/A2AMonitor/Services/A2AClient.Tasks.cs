using System.Text.Json;
using A2AMonitor.Models;

namespace A2AMonitor.Services;

public sealed partial class A2AClient
{
    private static string Segment(string? value) =>
        string.IsNullOrWhiteSpace(value) || value is "." or ".." || value.IndexOfAny(['/', '\\']) >= 0
            ? throw new InvalidOperationException("Missing or invalid resource identifier.")
            : Uri.EscapeDataString(value);

    private static string SessionPath(AgentTask task) =>
        $"/v1/agent/workspaces/{Segment(task.EffectiveWorkspaceId)}/sessions/{Segment(task.EffectiveSessionId)}";

    public async Task FollowTaskAsync(AgentTask task, Action<string, string> update, Action<ReplayEntry> onAction, CancellationToken ct)
    {
        var workspace = task.EffectiveWorkspaceId;
        var path = $"/v1/agent/workspaces/{Segment(workspace)}/events";
        using var request = CreateRequest(HttpMethod.Get, path);
        if (!request.Headers.Contains("Authorization")) return;
        request.Headers.Accept.ParseAdd("text/event-stream");
        using var response = await _http.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, ct);
        if (!response.IsSuccessStatusCode || response.Content.Headers.ContentType?.MediaType != "text/event-stream") return;
        await using var stream = await response.Content.ReadAsStreamAsync(ct);
        using var reader = new StreamReader(stream);
        var activity = new TaskActivity(workspace, task.Id, onAction);
        update("Connected", "No activity received for this task yet.");
        while (await reader.ReadLineAsync(ct) is string line)
        {
            ct.ThrowIfCancellationRequested();
            if (activity.ReadLine(line)) update("Connected", string.Join("   /   ", activity.Items));
        }
    }

    private async Task<JsonElement> ReadTaskDataAsync(string path, CancellationToken ct)
    {
        using var request = CreateRequest(HttpMethod.Get, path);
        using var response = await _http.SendAsync(request, ct);
        response.EnsureSuccessStatusCode();
        return JsonSerializer.Deserialize<JsonElement>(await response.Content.ReadAsStringAsync(ct));
    }

    public async Task<OutputPage> ReadOutputAsync(AgentTask task, long cursor, CancellationToken ct)
    {
        var data = await ReadTaskDataAsync($"/v1/agent/tasks/{Segment(task.Id)}/output?since={cursor}", ct);
        return TaskHistory.Output(data, task.Id, cursor, task.EffectiveWorkspaceId);
    }

    public async Task<(List<ReplayEntry> Entries, bool More)> ReadHistoryAsync(AgentTask task, int limit, CancellationToken ct)
    {
        var path = string.IsNullOrWhiteSpace(task.EffectiveWorkspaceId)
            ? $"/v1/agent/runtime/sessions/{Segment(task.EffectiveSessionId)}"
            : SessionPath(task);
        var data = await ReadTaskDataAsync($"{path}/messages?limit={limit}", ct);
        var more = data.ValueKind == JsonValueKind.Object &&
            ((data.TryGetProperty("hasMore", out var flag) || data.TryGetProperty("has_more", out flag))
                && flag.ValueKind == JsonValueKind.True ||
             data.TryGetProperty("total", out var count) && count.ValueKind == JsonValueKind.Number && count.GetInt32() > limit);
        return (TaskHistory.Messages(data, task.EffectiveSessionId!, task.EffectiveWorkspaceId), more);
    }

    public async Task RequeueAsync(string taskId, CancellationToken ct)
    {
        using var request = CreateRequest(HttpMethod.Post, $"/v1/agent/tasks/{Segment(taskId)}/requeue");
        using var response = await _http.SendAsync(request, ct);
        response.EnsureSuccessStatusCode();
    }

    public async Task<(string? TaskId, string? Reply)> ResumeAsync(AgentTask task, string text, string model, CancellationToken ct)
    {
        var body = new { prompt = text, agent = task.AgentType ?? "build", model };
        using var request = CreateRequest(HttpMethod.Post, SessionPath(task) + "/resume", body);
        using var response = await _http.SendAsync(request, ct);
        response.EnsureSuccessStatusCode();
        var data = JsonSerializer.Deserialize<JsonElement>(await response.Content.ReadAsStringAsync(ct));
        var status = TaskHistory.Text(data, "status");
        if (data.TryGetProperty("success", out var success) && success.ValueKind == JsonValueKind.False ||
            TaskHistory.Text(data, "error") != null || status is "failed" or "cancelled" or "error")
            throw new InvalidOperationException("The session could not be resumed.");
        var id = TaskHistory.Text(data, "task_id");
        if (id != null)
        {
            _ = Segment(id);
            return (id, null);
        }
        var reply = TaskHistory.Text(data, "result") ?? TaskHistory.Text(data, "response");
        if (reply != null && (status is "completed" or "resumed" || success.ValueKind == JsonValueKind.True))
            return (null, reply);
        throw new InvalidDataException("No task or reply was confirmed. Check history before resending.");
    }
}
