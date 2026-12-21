using System.Text.Json;

namespace A2AMonitor.Models;

public sealed record ReplayEntry(string Label, string Body, string Time = "", bool IsAction = false)
{
    public bool IsUser => Label == "You";
    public string? ActionId { get; init; }
    public string? ActionSummary { get; init; }
    public long Cursor { get; init; }
    public string? TaskId { get; init; }
}

public sealed record OutputPage(List<ReplayEntry> Events, long Next, bool More,
    List<ReplayEntry>? Actions = null);

public static class TaskHistory
{
    private static JsonElement Field(JsonElement item, string key) =>
        item.ValueKind == JsonValueKind.Object && item.TryGetProperty(key, out var field) ? field : default;

    public static string? Text(JsonElement item, string key) =>
        Field(item, key) is { ValueKind: JsonValueKind.String } field && !string.IsNullOrWhiteSpace(field.GetString())
            ? field.GetString() : null;

    private static void Match(JsonElement item, string key, string expected)
    {
        if (Field(item, key).ValueKind is not (JsonValueKind.Undefined or JsonValueKind.Null) && Text(item, key) != expected)
            throw new InvalidDataException("Replay identity does not match the selected task or session.");
    }

    private static string Time(JsonElement item)
    {
        var value = Text(item, "timestamp") ?? Text(item, "created_at") ?? Text(Field(item, "time"), "created");
        return DateTimeOffset.TryParse(value, out var stamp) ? stamp.ToLocalTime().ToString("MMM d, HH:mm:ss") : "";
    }

    internal static ReplayEntry? ReadPart(JsonElement item, string label, string time, string? fallback = null,
        string? eventName = null)
    {
        var part = Field(Field(item, "properties"), "part") is { ValueKind: JsonValueKind.Object } update ? update :
            Field(item, "part") is { ValueKind: JsonValueKind.Object } nested ? nested :
            Field(item, "payload") is { ValueKind: JsonValueKind.Object } payload ? payload : item;
        var state = Field(part, "state");
        var type = eventName ?? Text(item, "codetether_event_type") ?? Text(item, "type") ?? Text(part, "type");
        if (type == "message.part.updated") type = Text(part, "type");
        if (type is "agent.reasoning" or "reasoning" or "part.reasoning" or "thinking" or "redacted_thinking") return null;
        var call = Text(part, "call_id") ?? Text(part, "callID") ?? Text(part, "tool_call_id");
        var partId = Text(part, "part_id") ?? Text(part, "id");
        var id = call != null ? "call:" + call : partId != null ? "part:" + partId : null;
        var task = Text(item, "task_id") ?? Text(part, "task_id");
        if (type is "step_start" or "step-start" or "part.step-start" or "step_finish" or "step-finish" or "part.step-finish")
            return new(type.EndsWith("start", StringComparison.Ordinal) ? "Step started" : "Step finished",
                "Execution step", time, true) { ActionId = id, TaskId = task };
        var tool = Text(part, "tool") ?? Text(part, "tool_name") ?? Text(item, "tool") ?? Text(Field(part, "function"), "name");
        var content = Text(part, "text") ?? Text(part, "content") ?? Text(part, "output") ??
                      Text(part, "message") ?? (part.ValueKind == JsonValueKind.String ? part.GetString() : null);
        if (tool != null || type is "tool" or "tool_use" or "tool_call" or "tool_result" or "action" or "subtask"
            or "part.tool" or "tool.started" or "tool.completed" or "tool.call" or "tool.result")
        {
            var name = (tool ?? Text(part, "name") ?? "Tool").Trim();
            if (name.Length > 64) name = name[..64];
            var status = Text(state, "status") ?? Text(part, "status");
            var summary = status switch
            {
                "error" or "failed" => "Failed", "running" or "started" => "Running",
                "completed" or "success" => "Completed", "cancelled" or "canceled" => "Cancelled",
                "pending" => "Pending", _ when Text(state, "error") != null => "Failed",
                _ when type is "tool.call" or "tool_call" or "tool.started" => "Running",
                _ when type is "tool.result" or "tool_result" or "tool.completed" => "Completed",
                _ => "Recorded"
            };
            // Full replay retains the recorded result. Live events and the action list use labels only.
            var result = eventName != null ? summary : Text(state, "output") ?? Text(state, "error") ??
                Text(state, "title") ?? Text(part, "result") ?? content ?? fallback ?? summary;
            return new(name, result, time, true) { ActionSummary = summary, ActionId = id, TaskId = task };
        }
        var body = content ?? fallback;
        return string.IsNullOrWhiteSpace(body) ? null : new(label, body, time);
    }

    // Older workers serialize the event stream as newline-delimited JSON in result/output.
    // Preserve ordinary multiline replies and code samples as a single message.
    public static List<ReplayEntry> Result(string? body, string label = "Agent", string time = "")
    {
        if (string.IsNullOrWhiteSpace(body)) return [];
        var first = body.AsSpan().TrimStart()[0];
        if (first is not ('{' or '[')) return [new(label, body, time)];
        var events = new List<ReplayEntry>();
        bool Append(JsonElement item)
        {
            var type = Text(item, "type") ?? Text(item, "codetether_event_type");
            if (type == null) return false;
            if (ReadPart(item, label, time) is { } entry) events.Add(entry);
            else if (type is not ("agent.reasoning" or "reasoning" or "part.reasoning" or "thinking" or "redacted_thinking" or "message.part.updated"))
                return false;
            return true;
        }
        try
        {
            if (first == '[')
            {
                using var doc = JsonDocument.Parse(body);
                if (doc.RootElement.GetArrayLength() == 0 || !doc.RootElement.EnumerateArray().All(Append))
                    return [new(label, body, time)];
            }
            else
            {
                foreach (var line in body.Split('\n', StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries))
                {
                    using var doc = JsonDocument.Parse(line);
                    if (!Append(doc.RootElement)) return [new(label, body, time)];
                }
            }
        }
        catch (JsonException) { return [new(label, body, time)]; }
        return events;
    }

    public static void AppendOutcome(List<ReplayEntry> transcript, AgentTask task)
    {
        var recorded = transcript.Where(item => !item.IsUser)
            .Select(item => (item.IsAction, item.Body)).ToHashSet();
        foreach (var entry in Result(task.Result))
            if (!recorded.Contains((entry.IsAction, entry.Body))) transcript.Add(entry);
        if (!string.IsNullOrWhiteSpace(task.Error) &&
            !transcript.Any(item => item.Label == "Error" && item.Body == task.Error))
            transcript.Add(new("Error", task.Error));
    }

    public static List<ReplayEntry> Messages(JsonElement root, string session, string workspace)
    {
        void Verify(JsonElement value)
        {
            Match(value, "session_id", session);
            Match(value, "sessionID", session);
            Match(value, "workspace_id", workspace);
            Match(value, "codebase_id", workspace);
        }

        Verify(root);
        var messages = root.ValueKind == JsonValueKind.Array ? root : Field(root, "messages");
        if (messages.ValueKind != JsonValueKind.Array) throw new InvalidDataException("Invalid session history.");
        var entries = new List<ReplayEntry>();
        foreach (var message in messages.EnumerateArray())
        {
            Verify(message);
            var info = Field(message, "info");
            Verify(info);
            var role = Text(message, "role") ?? Text(info, "role") ?? "assistant";
            var taskId = Text(message, "task_id") ?? Text(info, "task_id");
            if (role == "reasoning") continue;
            var label = role switch { "user" => "You", "assistant" => "Agent", _ => role };
            var parts = Field(message, "parts");
            if (parts.ValueKind != JsonValueKind.Array) parts = Field(message, "content");
            var start = entries.Count;
            if (parts.ValueKind == JsonValueKind.Array)
            {
                foreach (var part in parts.EnumerateArray())
                {
                    Verify(part);
                    if (ReadPart(part, label, Time(message)) is { } entry) entries.Add(entry);
                }
            }
            if (start == entries.Count && ReadPart(message, label, Time(message), Text(info, "content")) is { } plain)
                entries.Add(plain);
            if (Field(message, "tool_calls") is { ValueKind: JsonValueKind.Array } calls)
            {
                foreach (var call in calls.EnumerateArray())
                {
                    Verify(call);
                    if (ReadPart(call, "Tool", Time(message)) is { } action) entries.Add(action);
                }
            }
            for (int i = start; i < entries.Count; i++)
            {
                var entry = entries[i];
                if (!entry.IsAction) continue;
                entries[i] = entry with { TaskId = entry.TaskId != null && taskId != null && entry.TaskId != taskId
                    ? null : entry.TaskId ?? taskId };
            }
        }
        return entries;
    }

    public static OutputPage Output(JsonElement root, string taskId, long since, string? workspace = null)
    {
        Match(root, "task_id", taskId);
        if (!string.IsNullOrEmpty(workspace)) Match(root, "workspace_id", workspace);
        var outputs = root.ValueKind == JsonValueKind.Array ? root : Field(root, "outputs");
        if (outputs.ValueKind != JsonValueKind.Array) throw new InvalidDataException("Invalid task output.");
        var entries = new List<ReplayEntry>();
        long next = since;
        foreach (var item in outputs.EnumerateArray())
        {
            var start = entries.Count;
            Match(item, "task_id", taskId);
            if (!string.IsNullOrEmpty(workspace)) Match(item, "workspace_id", workspace);
            var cursor = Field(item, "cursor");
            if (cursor.ValueKind != JsonValueKind.Undefined)
            {
                if (cursor.ValueKind != JsonValueKind.Number || !cursor.TryGetInt64(out var n) || n < 1)
                    throw new InvalidDataException("Invalid output cursor.");
                if (n <= next) continue;
                if (n != next + 1) throw new InvalidDataException("Gap in task output. Refresh the replay.");
                next = n;
            }
            var payload = Field(item, "event") is { ValueKind: JsonValueKind.Object } evt ? evt : item;
            Match(payload, "task_id", taskId);
            if (!string.IsNullOrEmpty(workspace)) Match(payload, "workspace_id", workspace);
            if (ReadPart(payload, "Output", Time(item), Text(item, "output")) is { } parsed)
            {
                if (parsed.IsAction) entries.Add(parsed);
                else entries.AddRange(Result(parsed.Body, parsed.Label, parsed.Time));
            }
            for (var i = start; i < entries.Count; i++)
            {
                var entry = entries[i];
                if (!entry.IsAction) continue;
                if (entry.TaskId != null && entry.TaskId != taskId) throw new InvalidDataException("Unexpected action task.");
                entries[i] = entry with { Cursor = next, TaskId = taskId,
                    ActionId = entry.ActionId ?? (cursor.ValueKind == JsonValueKind.Number ? $"chunk:{next}:{i-start}" : null) };
            }
        }
        var more = Field(root, "has_more").ValueKind == JsonValueKind.True;
        var reported = Field(root, "next_cursor");
        if (more && next <= since || reported.ValueKind == JsonValueKind.Number && reported.GetInt64() != next)
            throw new InvalidDataException("Task output cursor is inconsistent.");
        List<ReplayEntry>? actions = null;
        if (Field(root, "actions") is { ValueKind: JsonValueKind.Array } projected)
        {
            if (Text(root, "task_id") != taskId || Field(root, "action_count") is not { ValueKind: JsonValueKind.Number } size
                || !size.TryGetInt32(out var count)
                || count != projected.GetArrayLength()) throw new InvalidDataException("Invalid action count.");
            actions = [];
            foreach (var item in projected.EnumerateArray())
            {
                Match(item, "task_id", taskId);
                if (!string.IsNullOrEmpty(workspace)) Match(item, "workspace_id", workspace);
                if (ReadPart(item, "Action", Time(item)) is not { IsAction: true } entry ||
                    Text(item, "action_id") is not { } id || Field(item, "output_cursor") is not { ValueKind: JsonValueKind.Number } offset
                    || !offset.TryGetInt64(out var position)
                    || position <= since || position > next) throw new InvalidDataException("Invalid action summary.");
                actions.Add(entry with { ActionId = id, Cursor = position, TaskId = taskId });
            }
        }
        return new(entries, next, more, actions);
    }
}
