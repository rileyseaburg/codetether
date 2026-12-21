namespace A2AMonitor.Models;

// One instance per expanded task. A replay can arrive after a newer live update.
public sealed class TaskActions(string taskId)
{
    private readonly Dictionary<string, ReplayEntry> _items = new(StringComparer.Ordinal);
    private bool _allProjected = true;
    public List<ReplayEntry> Rows => _items.Values.OrderBy(e => e.Cursor).ToList();
    public bool Complete { get; private set; }
    public string Caption => _items.Count == 0 && !Complete ? "Sub-actions" :
        $"Sub-actions ({_items.Count}{(Complete ? "" : "+")})";

    public void Page(OutputPage page)
    {
        _allProjected &= page.Actions != null;
        Complete = _allProjected && !page.More;
        foreach (var entry in page.Actions ?? page.Events) Add(entry);
    }

    public bool Add(ReplayEntry entry)
    {
        if (!entry.IsAction || entry.TaskId != taskId) return false;
        if (entry.ActionSummary != null) entry = entry with { Body = entry.ActionSummary };
        var anonymous = "signal:" + entry.Label;
        if (entry.ActionId == null && _items.Values.Any(item => item.ActionId != null && item.Label == entry.Label))
            return false;
        if (entry.ActionId != null) _items.Remove(anonymous);
        var key = entry.ActionId ?? anonymous;
        if (_items.TryGetValue(key, out var previous))
        {
            if (entry.Cursor < previous.Cursor || entry == previous) return false;
            if (entry.Cursor == previous.Cursor && previous.Body is "Completed" or "Failed" or "Cancelled"
                && entry.Body is "Running" or "Pending" or "Recorded") return false;
            if (entry.Time == "") entry = entry with { Time = previous.Time };
        }
        _items[key] = entry;
        return true;
    }
}
