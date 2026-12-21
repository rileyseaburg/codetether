using System.Net;
using A2AMonitor.Services;

internal static class SessionTests
{
    public static async Task RunAsync()
    {
        var backend = new Backend();
        var store = new MemoryStore();
        var auth = new AuthService(new HttpClient(backend), store);
        var api = new A2AClient(auth, backend);
        await auth.LoginAsync("test@example.invalid", "");
        await Task.WhenAll(api.FetchTasksAsync(), api.FetchMessagesAsync(), api.FetchAgentWorkersAsync());
        if (backend.Renewals != 1 || backend.Reads != 6 || !auth.IsAuthenticated)
            throw new Exception("Three concurrent 401s should share one renewal and retry each read once.");

        await auth.SetHelloAsync(true, () => Task.FromResult(true));
        var restored = new AuthService(new HttpClient(backend), store);
        await restored.RestoreSessionAsync();
        if (restored.IsAuthenticated || restored.AuthorizationHeader != null || !restored.HelloRequired)
            throw new Exception("Saved session restored without Windows Hello.");
        await restored.RestoreSessionAsync(() => Task.FromResult(false));
        if (restored.IsAuthenticated || restored.AuthorizationHeader != null)
            throw new Exception("Canceled Windows Hello unlocked the session.");
        restored.EnableGuestMode();
        await restored.LogoutAsync();
        if (store.Data == null || !restored.HelloRequired)
            throw new Exception("Leaving guest mode removed a locked session.");
        await restored.RestoreSessionAsync(() => Task.FromResult(true));
        if (!restored.IsAuthenticated || !restored.HelloRequired)
            throw new Exception("Windows Hello did not unlock a saved session.");
        await restored.SetHelloAsync(false, () => Task.FromResult(false));
        if (!restored.HelloRequired) throw new Exception("Canceled verification disabled Windows Hello.");
        await restored.SetHelloAsync(false, () => Task.FromResult(true));
        if (restored.HelloRequired) throw new Exception("Verified user could not disable Windows Hello.");
        Console.WriteLine("Concurrent renewal and saved session unlock passed.");

        var oldStore = new MemoryStore { Data = """{"AccessToken":"old","AuthMode":"server"}"""u8.ToArray() };
        var expired = new AuthService(new HttpClient(backend), oldStore);
        var signIns = 0;
        expired.SessionExpired += () => signIns++;
        await expired.RestoreSessionAsync();
        try { await new A2AClient(expired, backend).FetchTasksAsync(); }
        catch (UnauthorizedAccessException) { }
        if (signIns != 1 || expired.IsAuthenticated || backend.Renewals != 1)
            throw new Exception("A legacy session with no refresh token must trigger sign-in directly.");

        foreach (var (status, repeat) in new[] {
            (HttpStatusCode.Unauthorized, false), (HttpStatusCode.BadRequest, false), (HttpStatusCode.OK, true) })
        {
            var denied = new Backend { RefreshStatus = status, RejectRenewed = repeat };
            var saved = new MemoryStore();
            var session = new AuthService(new HttpClient(denied), saved);
            var client = new A2AClient(session, denied);
            var prompts = 0;
            session.SessionExpired += () => Interlocked.Increment(ref prompts);
            await session.LoginAsync("test@example.invalid", "");
            try { await Task.WhenAll(client.FetchTasksAsync(), client.FetchMessagesAsync(), client.FetchAgentWorkersAsync()); }
            catch (UnauthorizedAccessException) { }
            catch (OperationCanceledException) { }
            if (session.IsAuthenticated || session.AuthorizationHeader != null || saved.Data != null ||
                prompts != 1 || denied.Renewals != 1 || denied.Reads > 6)
                throw new Exception("Rejected renewal or repeated 401 must prompt once and end the session.");
        }

        var service = new Backend { RefreshStatus = HttpStatusCode.ServiceUnavailable };
        var active = new AuthService(new HttpClient(service), new MemoryStore());
        var requests = new A2AClient(active, service);
        await active.LoginAsync("test@example.invalid", "");
        try { await requests.FetchTasksAsync(); throw new Exception("Expected transient refresh error."); }
        catch (HttpRequestException e) when (e.StatusCode == HttpStatusCode.ServiceUnavailable) { }
        if (!active.IsAuthenticated) throw new Exception("Transient refresh error signed the user out.");
        service.RefreshStatus = HttpStatusCode.OK;
        try { await requests.CancelTaskAsync("task"); throw new Exception("Retried a mutation."); }
        catch (UnauthorizedAccessException) { }
        if (service.Writes != 1 || !active.IsAuthenticated) throw new Exception("Unexpected write retry or sign-out.");
        Console.WriteLine("Missing or rejected renewal, repeated 401, transient errors and write protection passed.");
    }

    private sealed class MemoryStore : ISessionStore
    {
        public byte[]? Data;
        public byte[]? Read() => Data;
        public void Write(byte[]? data) => Data = data;
    }

    private sealed class Backend : HttpMessageHandler
    {
        public int Reads, Renewals, Writes;
        public bool RejectRenewed;
        public HttpStatusCode RefreshStatus = HttpStatusCode.OK;
        protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken ct)
        {
            var path = request.RequestUri!.AbsolutePath;
            if (path == "/v1/auth/login")
                return new(HttpStatusCode.OK) { Content = new StringContent("""{"access_token":"old","refresh_token":"mock"}""") };
            if (path == "/v1/auth/refresh")
            {
                Interlocked.Increment(ref Renewals);
                await Task.Delay(30, ct);
                return new(RefreshStatus) { Content = new StringContent("""{"access_token":"renewed"}""") };
            }
            if (request.Method == HttpMethod.Post) Interlocked.Increment(ref Writes);
            else Interlocked.Increment(ref Reads);
            return !RejectRenewed && request.Headers.Authorization?.Parameter == "renewed"
                ? new(HttpStatusCode.OK) { Content = new StringContent("[]") }
                : new(HttpStatusCode.Unauthorized);
        }
    }
}
