using System.Text.Json;
using System.Text.Json.Serialization;

namespace A2AMonitor.Models;

/// <summary>
/// Shared A2A platform models matching api.codetether.run, Web UI, and iOS A2AMonitor.
/// </summary>
public sealed class AgentWorker
{
    [JsonPropertyName("worker_id")]
    public string WorkerId { get; set; } = string.Empty;

    [JsonPropertyName("name")]
    public string? Name { get; set; }

    [JsonPropertyName("status")]
    public string Status { get; set; } = "offline";

    [JsonPropertyName("capabilities")]
    public List<string> Capabilities { get; set; } = [];

    [JsonPropertyName("workspaces")]
    public List<string> Workspaces { get; set; } = [];

    [JsonPropertyName("models")]
    public List<JsonElement> RawModels { get; set; } = [];

    [JsonPropertyName("runtime")]
    public string? Runtime { get; set; }

    [JsonPropertyName("hostname")]
    public string? Hostname { get; set; }

    [JsonIgnore]
    public string DisplayName => string.IsNullOrWhiteSpace(Name) ? WorkerId : Name!;

    [JsonIgnore]
    public bool IsOnline => Status.Equals("active", StringComparison.OrdinalIgnoreCase)
                         || Status.Equals("online", StringComparison.OrdinalIgnoreCase);

    [JsonIgnore]
    public bool SupportsWorkSessions => Capabilities.Any(c =>
        c.Equals("session-context", StringComparison.OrdinalIgnoreCase));

    [JsonIgnore]
    public bool IsHarvester => Capabilities.Any(c =>
        c.Contains("harvester", StringComparison.OrdinalIgnoreCase) ||
        c.Contains("kubevirt", StringComparison.OrdinalIgnoreCase));

    [JsonIgnore]
    public IReadOnlyList<WorkerModelOption> ModelOptions => WorkerModelOption.Parse(RawModels);
}

public sealed record WorkerModelOption(string Id, string Name, string ProviderName)
{
    public bool IsDefault { get; init; }
    public string Display => IsDefault ? $"Default · {Id}" : Id;

    public static IReadOnlyList<WorkerModelOption> Parse(IEnumerable<JsonElement> raw)
    {
        var seen = new HashSet<string>(StringComparer.Ordinal);
        var list = new List<WorkerModelOption>();

        foreach (var el in raw)
        {
            string? id = null;
            string? name = null;
            string? provider = null;

            if (el.ValueKind == JsonValueKind.String)
            {
                id = el.GetString();
            }
            else if (el.ValueKind == JsonValueKind.Object)
            {
                if (el.TryGetProperty("id", out var idProp)) id = idProp.GetString();
                if (el.TryGetProperty("name", out var nProp)) name = nProp.GetString();
                if (el.TryGetProperty("provider", out var pProp)) provider = pProp.GetString();
                if (string.IsNullOrWhiteSpace(provider) && el.TryGetProperty("provider_name", out var pnProp))
                    provider = pnProp.GetString();
            }

            if (string.IsNullOrWhiteSpace(id) || !seen.Add(id)) continue;

            var slash = id.IndexOf('/');
            var derivedProvider = slash > 0 ? id[..slash] : "Default";
            var derivedName = slash > 0 && slash < id.Length - 1 ? id[(slash + 1)..] : id;

            list.Add(new WorkerModelOption(
                id,
                string.IsNullOrWhiteSpace(name) ? derivedName : name!,
                string.IsNullOrWhiteSpace(provider) ? derivedProvider : provider!));
        }

        return list;
    }

}

// The server owns account membership and provider routing. Only the catalog's
// declared default represents a default choice.
public sealed record AccountModels(IReadOnlyList<WorkerModelOption> Options)
{
    public static AccountModels Empty { get; } = new([]);
    public WorkerModelOption? Default => Options.FirstOrDefault(m => m.IsDefault);

    public static AccountModels Parse(JsonElement data, string? tenantId)
    {
        bool InScope(JsonElement item) => item.ValueKind != JsonValueKind.Object ||
            !item.TryGetProperty("tenant_id", out var tenant) || tenant.ValueKind == JsonValueKind.Null ||
            (tenant.ValueKind == JsonValueKind.String && tenant.GetString() == tenantId);
        if (data.ValueKind != JsonValueKind.Object || !InScope(data) ||
            !data.TryGetProperty("models", out var models) || models.ValueKind != JsonValueKind.Array)
            throw new InvalidDataException("Invalid model catalog for this account.");
        var preferred = data.TryGetProperty("default", out var value) && value.ValueKind == JsonValueKind.String
            ? value.GetString() : null;
        return new(WorkerModelOption.Parse(models.EnumerateArray().Where(InScope))
            .Select(m => m with { IsDefault = m.Id == preferred })
            .OrderByDescending(m => m.IsDefault).ToList());
    }

    public string Resolve(string? choice)
    {
        var model = choice == null ? Default : Options.FirstOrDefault(m => m.Id == choice);
        return model?.Id ?? throw new InvalidDataException(Options.Count == 0
            ? "No account models available. Refresh the model list."
            : "Choose an available account model before sending.");
    }
}

public sealed class Codebase
{
    [JsonPropertyName("id")]
    public string Id { get; set; } = string.Empty;

    [JsonPropertyName("name")]
    public string Name { get; set; } = string.Empty;

    [JsonPropertyName("path")]
    public string Path { get; set; } = string.Empty;

    [JsonPropertyName("worker_id")]
    public string? WorkerId { get; set; }

    [JsonPropertyName("description")]
    public string? Description { get; set; }
}

public sealed class AgentTask
{
    [JsonPropertyName("target_agent_name")]
    public string? AgentName { get; set; }

    [JsonPropertyName("agent_type")]
    public string? AgentType { get; set; }

    [JsonPropertyName("worker_id")]
    public string? WorkerId { get; set; }

    [JsonPropertyName("id")]
    public string Id { get; set; } = string.Empty;

    [JsonPropertyName("title")]
    public string Title { get; set; } = string.Empty;

    [JsonPropertyName("description")]
    public string? Description { get; set; }

    [JsonPropertyName("prompt")]
    public string? Prompt { get; set; }

    [JsonPropertyName("status")]
    public string Status { get; set; } = "pending";

    [JsonPropertyName("priority")]
    public JsonElement? Priority { get; set; }

    [JsonIgnore]
    public string PriorityDisplay => Priority switch
    {
        null => "normal",
        { ValueKind: JsonValueKind.String } e => e.GetString() ?? "normal",
        { ValueKind: JsonValueKind.Number } e => e.GetRawText(),
        _ => "normal"
    };

    [JsonPropertyName("codebase_id")]
    public string? CodebaseId { get; set; }

    [JsonPropertyName("workspace_id")]
    public string? WorkspaceId { get; set; }

    [JsonPropertyName("session_id")]
    public string? DirectSessionId { get; set; }

    [JsonPropertyName("result")]
    public string? Result { get; set; }

    [JsonPropertyName("error")]
    public string? Error { get; set; }

    [JsonPropertyName("model")]
    public string? Model { get; set; }

    [JsonPropertyName("created_at")]
    public string? CreatedAt { get; set; }

    [JsonPropertyName("metadata")]
    public Dictionary<string, JsonElement>? Metadata { get; set; }

    [JsonIgnore]
    public string? EffectiveSessionId
    {
        get
        {
            if (Metadata is not null)
            {
                if (Metadata.TryGetValue("worker_session_id", out var ws) && ws.ValueKind == JsonValueKind.String)
                    return ws.GetString();
                if (Metadata.TryGetValue("session_id", out var s) && s.ValueKind == JsonValueKind.String)
                    return s.GetString();
            }
            return DirectSessionId;
        }
    }

    public string? MetadataString(string key) =>
        Metadata is not null && Metadata.TryGetValue(key, out var val) && val.ValueKind == JsonValueKind.String
            ? val.GetString()
            : null;

    [JsonIgnore]
    public bool IsRunning => Status?.ToLowerInvariant() is "pending" or "queued" or "running" or "working"
        or "accepted" or "submitted" or "executing" or "claimed";

    [JsonIgnore]
    public string EffectiveWorkspaceId => WorkspaceId ?? CodebaseId ?? string.Empty;

    [JsonIgnore]
    public string EffectivePrompt => !string.IsNullOrWhiteSpace(Prompt) ? Prompt! : (Description ?? Title);
}

public sealed class RuntimeSession
{
    [JsonPropertyName("id")]
    public string Id { get; set; } = string.Empty;

    [JsonPropertyName("project_id")]
    public string? ProjectId { get; set; }

    [JsonPropertyName("title")]
    public string? Title { get; set; }

    [JsonPropertyName("worker_id")]
    public string? WorkerId { get; set; }

    [JsonPropertyName("model")]
    public string? Model { get; set; }

    [JsonPropertyName("updated_at")]
    public string? UpdatedAt { get; set; }
}

public sealed class RuntimeSessionsResponse
{
    [JsonPropertyName("sessions")]
    public List<RuntimeSession> Sessions { get; set; } = [];
}

public sealed class MonitorMessage
{
    [JsonPropertyName("id")]
    public string Id { get; set; } = Guid.NewGuid().ToString();

    [JsonPropertyName("timestamp")]
    public string? Timestamp { get; set; }

    [JsonPropertyName("type")]
    public string Type { get; set; } = "agent";

    [JsonPropertyName("agent_name")]
    public string AgentName { get; set; } = string.Empty;

    [JsonPropertyName("content")]
    public string Content { get; set; } = string.Empty;
}

public sealed class UserSession
{
    [JsonPropertyName("tenant_id")]
    public string? TenantId { get; set; }

    [JsonPropertyName("user_id")]
    public string UserId { get; set; } = string.Empty;

    [JsonPropertyName("email")]
    public string Email { get; set; } = string.Empty;

    [JsonPropertyName("username")]
    public string Username { get; set; } = string.Empty;

    [JsonPropertyName("name")]
    public string Name { get; set; } = string.Empty;

    [JsonPropertyName("session_id")]
    public string SessionId { get; set; } = string.Empty;

    [JsonPropertyName("roles")]
    public List<string> Roles { get; set; } = [];

    [JsonIgnore]
    public string DisplayName => !string.IsNullOrWhiteSpace(Name) ? Name : (!string.IsNullOrWhiteSpace(Email) ? Email : Username);
}

public sealed class WorkSession
{
    public Guid Id { get; set; } = Guid.NewGuid();
    public string WorkerId { get; set; } = string.Empty;
    public string WorkerName { get; set; } = string.Empty;
    public string WorkspaceId { get; set; } = string.Empty;
    public string WorkspaceName { get; set; } = string.Empty;
    public string WorkspacePath { get; set; } = string.Empty;
    public string? Model { get; set; }
    public string? ModelOverride { get; set; }
    public string Title { get; set; } = string.Empty;
    public string? RemoteSessionId { get; set; }
    public string? ExternalContextId { get; set; }
    public List<WorkTurn> Turns { get; set; } = [];
    public DateTimeOffset CreatedAt { get; set; } = DateTimeOffset.UtcNow;

    [JsonIgnore]
    public string ContextId => !string.IsNullOrWhiteSpace(ExternalContextId)
        ? ExternalContextId!
        : $"win-{Id.ToString().ToLowerInvariant()}";

    [JsonIgnore]
    public string? CurrentTaskId => Turns.LastOrDefault()?.TaskId;

    [JsonIgnore]
    public bool IsRunning => Turns.LastOrDefault() is { } last &&
        (last.Status.Equals("pending", StringComparison.OrdinalIgnoreCase) ||
         last.Status.Equals("working", StringComparison.OrdinalIgnoreCase) ||
         last.Status.Equals("running", StringComparison.OrdinalIgnoreCase));
}

public sealed class WorkTurn
{
    public Guid Id { get; set; } = Guid.NewGuid();
    public string Prompt { get; set; } = string.Empty;
    public string? TaskId { get; set; }
    public string Status { get; set; } = "pending";
    public string? Response { get; set; }
    public string? Error { get; set; }
    public List<string> Steers { get; set; } = [];
}

public sealed record RunnableArtifact(string Id, string Kind, string Title, string HtmlDocument);
