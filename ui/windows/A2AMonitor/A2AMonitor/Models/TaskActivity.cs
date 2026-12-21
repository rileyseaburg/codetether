using System.Text.Json;

namespace A2AMonitor.Models;

// Only task-addressed workspace events belong in this summary. The stream
// replays on reconnect, so keep recent distinct signals instead of counts.
public sealed class TaskActivity(string workspace, string taskId, Action<ReplayEntry>? onAction = null)
{
    private string _event = "", _data = "";
    private readonly List<string> _items = [];
    public IReadOnlyList<string> Items => _items;

    public bool ReadLine(string line)
    {
        if (line.StartsWith("event:", StringComparison.Ordinal)) _event = line[6..].Trim();
        if (line.StartsWith("data:", StringComparison.Ordinal)) _data = line[5..].Trim();
        if (line.Length != 0) return false;
        var (kind, data) = (_event, _data);
        _event = _data = "";
        if (data.Length == 0) return false;
        try
        {
            using var doc = JsonDocument.Parse(data);
            var frame = doc.RootElement;
            string? Field(string key) => TaskHistory.Text(frame, key);
            if (Field("task_id") != taskId ||
                frame.TryGetProperty("workspace_id", out _) && Field("workspace_id") != workspace) return false;
            string? Tool()
            {
                var name = Field(kind == "tool" ? "tool" : "tool_name")?.Trim();
                if (name == null) return null;
                var status = Field("status") ?? (frame.TryGetProperty("state", out var state)
                    ? TaskHistory.Text(state, "status") : null);
                var title = status is "error" or "failed" ? "Tool failed · " : "Tool · ";
                return title + name[..Math.Min(64, name.Length)];
            }
            var label = kind switch
            {
                "tool" or "part.tool" => Tool(),
                "part.step-start" => "Step started",
                "part.step-finish" => "Step finished",
                "part.text" when Field("text") != null || Field("delta") != null => "Output received",
                "message" when Field("type") == "error" => "Error reported",
                "message" or "text" when Field("content") != null => "Output received",
                "status" when Field("type") == "step_start" => "Step started",
                "status" when Field("type") == "step_finish" => "Step finished",
                "status" when Field("status") != null => "Status changed",
                _ => null
            };
            if (label == null) return false;
            var actionKind = kind == "status" ? Field("type") : kind;
            if (actionKind is "tool" or "part.tool" or "part.step-start" or "part.step-finish" or "step_start" or "step_finish"
                && TaskHistory.ReadPart(frame, label, "", eventName: actionKind) is { IsAction: true } action)
            {
                var cursor = frame.TryGetProperty("output_cursor", out var position) && position.ValueKind == JsonValueKind.Number
                    && position.TryGetInt64(out var value) && value > 0 ? value : 0;
                onAction?.Invoke(action with { Cursor = cursor, ActionId = Field("action_id") ?? action.ActionId
                    ?? (cursor > 0 ? $"chunk:{cursor}:0" : null) });
            }
            if (_items.FirstOrDefault() == label) return false;
            _items.Remove(label);
            _items.Insert(0, label);
            if (_items.Count > 3) _items.RemoveAt(3);
            return true;
        }
        catch (JsonException) { return false; }
    }
}
