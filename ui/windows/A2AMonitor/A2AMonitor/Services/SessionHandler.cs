using System.Net;
using System.Security.Cryptography;

namespace A2AMonitor.Services;

internal interface ISessionStore
{
    byte[]? Read();
    void Write(byte[]? data);
}

internal sealed class SessionStore(string path) : ISessionStore
{
    public byte[]? Read()
    {
        if (!OperatingSystem.IsWindows()) throw new PlatformNotSupportedException();
        return File.Exists(path)
            ? ProtectedData.Unprotect(File.ReadAllBytes(path), null, DataProtectionScope.CurrentUser) : null;
    }

    public void Write(byte[]? data)
    {
        if (!OperatingSystem.IsWindows()) throw new PlatformNotSupportedException();
        if (data == null) File.Delete(path);
        else File.WriteAllBytes(path, ProtectedData.Protect(data, null, DataProtectionScope.CurrentUser));
    }
}

// Both REST and streaming clients use this handler. Token exchange uses a separate client.
internal sealed class SessionHandler(AuthService auth, HttpMessageHandler inner) : DelegatingHandler(inner)
{
    protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken ct)
    {
        var session = auth.Session;
        var originalUri = request.RequestUri;
        var header = request.Headers.Authorization;
        var response = await base.SendAsync(request, ct);
        if (response.StatusCode != HttpStatusCode.Unauthorized || header == null) return response;
        response.Dispose();

        var renewed = await auth.RecoverAsync(session, header.ToString(), retry: true, ct);
        if (request.Method != HttpMethod.Get)
            throw new UnauthorizedAccessException("Session renewed. Check the task before trying the action again.");

        ct.ThrowIfCancellationRequested();
        if (session != auth.Session) throw new OperationCanceledException("The session changed.");
        using var retry = new HttpRequestMessage(HttpMethod.Get, originalUri);
        retry.Headers.TryAddWithoutValidation("Authorization", renewed);
        foreach (var accept in request.Headers.Accept) retry.Headers.Accept.Add(accept);
        response = await base.SendAsync(retry, ct);
        if (response.StatusCode != HttpStatusCode.Unauthorized) return response;
        response.Dispose();
        await auth.RecoverAsync(session, renewed, retry: false, ct);
        throw new UnauthorizedAccessException("Please sign in again.");
    }
}
