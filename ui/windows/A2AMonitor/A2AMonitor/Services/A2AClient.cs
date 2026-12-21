using System.Net.Http.Headers;
using System.Text;
using System.Text.Json;
using A2AMonitor.Models;

namespace A2AMonitor.Services;

/// <summary>
/// Unified A2A Platform HTTP + SSE client speaking the exact same contract as Web UI and iOS A2AMonitor.
/// </summary>
public sealed partial class A2AClient
{
    private readonly AuthService _auth;
    private readonly HttpClient _http;
    private readonly JsonSerializerOptions _json = new() { PropertyNameCaseInsensitive = true };

    public A2AClient(AuthService auth) : this(auth, new SocketsHttpHandler { UseCookies = false }) { }

    internal A2AClient(AuthService auth, HttpMessageHandler handler)
    {
        _auth = auth;
        _http = new HttpClient(new SessionHandler(auth, handler)) { Timeout = TimeSpan.FromSeconds(30) };
    }

    private HttpRequestMessage CreateRequest(HttpMethod method, string path, object? body = null)
    {
        var req = new HttpRequestMessage(method, $"{_auth.BaseUrl}{path}");
        if (_auth.AuthorizationHeader is { } header)
            req.Headers.TryAddWithoutValidation("Authorization", header);
        if (body is not null)
            req.Content = new StringContent(JsonSerializer.Serialize(body), Encoding.UTF8, "application/json");
        return req;
    }

    private static async Task EnsureSuccessDetailedAsync(HttpResponseMessage resp, string path, CancellationToken ct)
    {
        if (resp.IsSuccessStatusCode) return;
        var body = string.Empty;
        try { body = await resp.Content.ReadAsStringAsync(ct); } catch { }
        if (body.Length > 300) body = body[..300] + "…";
        throw new InvalidOperationException($"HTTP {(int)resp.StatusCode} ({resp.ReasonPhrase}) on {path}: {body}".TrimEnd(':', ' '));
    }

    public async Task<List<AgentWorker>> FetchAgentWorkersAsync(bool onlineOnly = false, CancellationToken ct = default)
    {
        var path = onlineOnly ? "/v1/agent/workers?online_only=true&exclude_offline_hours=24" : "/v1/agent/workers?exclude_offline_hours=24";
        using var req = CreateRequest(HttpMethod.Get, path);
        using var resp = await _http.SendAsync(req, ct);
        await EnsureSuccessDetailedAsync(resp, path, ct);
        var json = await resp.Content.ReadAsStringAsync(ct);
        return JsonSerializer.Deserialize<List<AgentWorker>>(json, _json) ?? [];
    }

    public async Task<AccountModels> FetchModelsAsync(CancellationToken ct)
    {
        if (!_auth.IsAuthenticated || _auth.IsGuestMode || _auth.AuthorizationHeader == null)
            return AccountModels.Empty;
        var tenantId = _auth.TenantId;
        using var req = CreateRequest(HttpMethod.Get, "/v1/agent/models");
        using var resp = await _http.SendAsync(req, ct);
        resp.EnsureSuccessStatusCode();
        var data = JsonSerializer.Deserialize<JsonElement>(await resp.Content.ReadAsStringAsync(ct));
        return AccountModels.Parse(data, tenantId);
    }

    public async Task<List<Codebase>> FetchCodebasesAsync(CancellationToken ct = default)
    {
        const string path = "/v1/agent/workspaces";
        using var req = CreateRequest(HttpMethod.Get, path);
        using var resp = await _http.SendAsync(req, ct);
        await EnsureSuccessDetailedAsync(resp, path, ct);
        var json = await resp.Content.ReadAsStringAsync(ct);
        return JsonSerializer.Deserialize<List<Codebase>>(json, _json) ?? [];
    }

    public async Task<List<AgentTask>> FetchTasksAsync(CancellationToken ct = default)
    {
        const string path = "/v1/agent/tasks";
        using var req = CreateRequest(HttpMethod.Get, path);
        using var resp = await _http.SendAsync(req, ct);
        await EnsureSuccessDetailedAsync(resp, path, ct);
        var json = await resp.Content.ReadAsStringAsync(ct);
        return JsonSerializer.Deserialize<List<AgentTask>>(json, _json) ?? [];
    }

    public async Task<AgentTask> FetchTaskAsync(string taskId, CancellationToken ct = default)
    {
        var path = $"/v1/agent/tasks/{Uri.EscapeDataString(taskId)}";
        using var req = CreateRequest(HttpMethod.Get, path);
        using var resp = await _http.SendAsync(req, ct);
        await EnsureSuccessDetailedAsync(resp, path, ct);
        var json = await resp.Content.ReadAsStringAsync(ct);
        var task = JsonSerializer.Deserialize<AgentTask>(json, _json);
        return task?.Id == taskId ? task : throw new InvalidDataException("Unexpected task identity.");
    }

    public async Task<List<RuntimeSession>> FetchRuntimeSessionsAsync(int limit = 50, CancellationToken ct = default)
    {
        var path = $"/v1/agent/runtime/sessions?limit={limit}&offset=0";
        using var req = CreateRequest(HttpMethod.Get, path);
        using var resp = await _http.SendAsync(req, ct);
        await EnsureSuccessDetailedAsync(resp, path, ct);
        var json = await resp.Content.ReadAsStringAsync(ct);
        return JsonSerializer.Deserialize<RuntimeSessionsResponse>(json, _json)?.Sessions ?? [];
    }

    public async Task<List<MonitorMessage>> FetchMessagesAsync(int limit = 100, CancellationToken ct = default)
    {
        var path = $"/v1/monitor/messages?limit={limit}";
        using var req = CreateRequest(HttpMethod.Get, path);
        using var resp = await _http.SendAsync(req, ct);
        await EnsureSuccessDetailedAsync(resp, path, ct);
        var json = await resp.Content.ReadAsStringAsync(ct);
        return JsonSerializer.Deserialize<List<MonitorMessage>>(json, _json) ?? [];
    }

    public async Task<AgentTask> CreateTaskAsync(
        string codebaseId,
        string title,
        string prompt,
        string targetWorkerId,
        string targetAgentName,
        string model,
        string contextId,
        string? resumeSessionId = null,
        CancellationToken ct = default)
    {
        var metadata = new Dictionary<string, string>
        {
            ["target_worker_id"] = targetWorkerId,
            ["target_agent_name"] = targetAgentName,
            ["context_id"] = contextId
        };
        if (!string.IsNullOrWhiteSpace(resumeSessionId))
            metadata["resume_session_id"] = resumeSessionId;

        var body = new
        {
            title,
            prompt,
            priority = 2,
            agent_type = "build",
            model,
            metadata
        };

        using var req = CreateRequest(HttpMethod.Post, $"/v1/agent/workspaces/{Uri.EscapeDataString(codebaseId)}/tasks", body);
        using var resp = await _http.SendAsync(req, ct);
        resp.EnsureSuccessStatusCode();
        var json = await resp.Content.ReadAsStringAsync(ct);
        using var doc = JsonDocument.Parse(json);
        return JsonSerializer.Deserialize<AgentTask>(doc.RootElement.GetProperty("task").GetRawText(), _json)
            ?? throw new InvalidOperationException("Server returned invalid task response.");
    }

    public async Task CancelTaskAsync(string taskId, CancellationToken ct = default)
    {
        using var req = CreateRequest(HttpMethod.Post, $"/v1/agent/tasks/{Uri.EscapeDataString(taskId)}/cancel");
        using var resp = await _http.SendAsync(req, ct);
        resp.EnsureSuccessStatusCode();
    }

    public async Task SendInterventionAsync(string agentId, string message, CancellationToken ct = default)
    {
        var body = new
        {
            agent_id = agentId,
            message,
            timestamp = DateTimeOffset.UtcNow.ToString("O")
        };
        using var req = CreateRequest(HttpMethod.Post, "/v1/monitor/intervene", body);
        using var resp = await _http.SendAsync(req, ct);
        resp.EnsureSuccessStatusCode();
    }

    public async Task SendAgentMessageAsync(string codebaseId, string message, CancellationToken ct = default)
    {
        using var req = CreateRequest(HttpMethod.Post, $"/v1/agent/workspaces/{Uri.EscapeDataString(codebaseId)}/message", new { message });
        using var resp = await _http.SendAsync(req, ct);
        resp.EnsureSuccessStatusCode();
    }

    /// <summary>
    /// Streams real-time SSE events from /v1/monitor/stream (messages + agent_status).
    /// </summary>
    public async Task StreamMonitorEventsAsync(
        Action<MonitorMessage> onMessage,
        Action<bool> onConnectionChanged,
        CancellationToken ct)
    {
        using var sseHttp = new HttpClient(new SessionHandler(_auth, new SocketsHttpHandler { UseCookies = false }))
        {
            Timeout = Timeout.InfiniteTimeSpan
        };

        var attempt = 0;
        while (!ct.IsCancellationRequested)
        {
            try
            {
                using var req = CreateRequest(HttpMethod.Get, "/v1/monitor/stream");
                req.Headers.Accept.Add(new MediaTypeWithQualityHeaderValue("text/event-stream"));
                using var resp = await sseHttp.SendAsync(req, HttpCompletionOption.ResponseHeadersRead, ct);
                resp.EnsureSuccessStatusCode();

                attempt = 0;
                onConnectionChanged(true);

                await using var stream = await resp.Content.ReadAsStreamAsync(ct);
                using var reader = new StreamReader(stream);

                string eventName = string.Empty;
                var dataBuilder = new StringBuilder();

                while (!ct.IsCancellationRequested)
                {
                    var line = await reader.ReadLineAsync(ct);
                    if (line is null) break;

                    if (line.Length == 0)
                    {
                        if (eventName == "message" && dataBuilder.Length > 0)
                        {
                            try
                            {
                                var msg = JsonSerializer.Deserialize<MonitorMessage>(dataBuilder.ToString(), _json);
                                if (msg is not null) onMessage(msg);
                            }
                            catch { /* Skip malformed SSE frame */ }
                        }
                        eventName = string.Empty;
                        dataBuilder.Clear();
                    }
                    else if (line.StartsWith("event:", StringComparison.Ordinal))
                    {
                        eventName = line[6..].Trim();
                    }
                    else if (line.StartsWith("data:", StringComparison.Ordinal))
                    {
                        dataBuilder.Append(line[5..].Trim());
                    }
                }
            }
            catch (UnauthorizedAccessException) { break; }
            catch (OperationCanceledException) when (ct.IsCancellationRequested)
            {
                break;
            }
            catch
            {
                onConnectionChanged(false);
                var delay = TimeSpan.FromSeconds(Math.Min(30, Math.Pow(2, attempt++)));
                try { await Task.Delay(delay, ct); } catch (OperationCanceledException) { break; }
            }
        }

        onConnectionChanged(false);
    }
}
