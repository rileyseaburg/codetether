using System.Diagnostics;
using System.Net;
using System.Net.Http.Headers;
using System.Net.Sockets;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using A2AMonitor.Models;
using CommunityToolkit.Mvvm.ComponentModel;

namespace A2AMonitor.Services;

/// <summary>
/// Zero-trust Keycloak OIDC (PKCE S256 + loopback callback) and legacy /v1/auth/login service
/// with Windows DPAPI encrypted persistence and coalesced token refresh.
/// </summary>
public sealed partial class AuthService : ObservableObject
{
    private const string KeycloakBaseUrl = "https://auth.quantum-forge.io/realms/quantum-forge/protocol/openid-connect";
    private const string OidcClientId = "codetether-ios";
    private const string OidcScopes = "openid profile email offline_access";

    private readonly HttpClient _http;
    private readonly SemaphoreSlim _refreshLock = new(1, 1);
    private readonly ISessionStore _store;
    internal object Session { get; private set; } = new();
    public event Action? SessionExpired;
    public bool HelloRequired { get; private set; }
    private sealed class SessionRejectedException(string message) : UnauthorizedAccessException(message);
    private readonly string _dpopKeyPath;
    private ECDsa? _dpopKey;

    private string _baseUrl = "https://api.codetether.run";
    private string _authMode = "server"; // "oidc" or "server"
    private string? _accessToken;
    private string? _refreshToken;
    private DateTimeOffset? _tokenExpiresAt;

    [ObservableProperty] private bool _isAuthenticated;
    [ObservableProperty] private bool _isLoading;
    [ObservableProperty] private bool _isGuestMode;
    [ObservableProperty] private UserSession? _currentUser;
    [ObservableProperty] private string? _errorMessage;

    public string BaseUrl
    {
        get => _baseUrl;
        set
        {
            if (Uri.TryCreate(value, UriKind.Absolute, out var uri) &&
                (uri.Scheme == Uri.UriSchemeHttps || uri.Scheme == Uri.UriSchemeHttp))
            {
                _baseUrl = value.TrimEnd('/');
            }
        }
    }

    public string? AuthorizationHeader => string.IsNullOrEmpty(_accessToken) ? null : $"Bearer {_accessToken}";

    // Local partition only. The server derives tenant authorization from the bearer token.
    public string? TenantId => _accessToken == null ? CurrentUser?.TenantId :
        ParseUserFromJwt(_accessToken)?.TenantId ?? CurrentUser?.TenantId;

    public AuthService() : this(new HttpClient(new SocketsHttpHandler
    {
        UseCookies = false,
        PooledConnectionLifetime = TimeSpan.FromMinutes(2)
    }) { Timeout = TimeSpan.FromSeconds(30) }, null) { }

    internal AuthService(HttpClient http, ISessionStore? store)
    {
        _http = http;

        var appData = Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
            "A2AMonitor");
        if (store == null) Directory.CreateDirectory(appData);
        _store = store ?? new SessionStore(Path.Combine(appData, "auth.dpapi"));
        _dpopKeyPath = Path.Combine(appData, "dpop.dpapi");
    }

    /// <summary>
    /// Sign in through the main CodeTether marketing UI (https://codetether.run/login),
    /// which resolves tenant subdomains and hands back the session via localhost POST.
    /// </summary>
    public async Task SignInWithCodeTetherWebAsync(string webOrigin = "https://codetether.run", CancellationToken ct = default)
    {
        IsLoading = true;
        ErrorMessage = null;
        try
        {
            var state = RandomBase64Url(24);
            var port = GetAvailableLoopbackPort();
            var redirectUri = $"http://127.0.0.1:{port}/auth/callback";

            using var listener = new HttpListener();
            listener.Prefixes.Add($"http://127.0.0.1:{port}/auth/");
            listener.Start();

            var loginUrl = $"{webOrigin.TrimEnd('/')}/login"
                + $"?native_redirect={Uri.EscapeDataString(redirectUri)}"
                + $"&state={Uri.EscapeDataString(state)}";

            Process.Start(new ProcessStartInfo(loginUrl) { UseShellExecute = true });

            var context = await listener.GetContextAsync().WaitAsync(TimeSpan.FromMinutes(3), ct);
            Dictionary<string, string> fields = new(StringComparer.OrdinalIgnoreCase);

            if (context.Request.HttpMethod.Equals("POST", StringComparison.OrdinalIgnoreCase))
            {
                using var reader = new StreamReader(context.Request.InputStream, context.Request.ContentEncoding);
                var body = await reader.ReadToEndAsync(ct);
                foreach (var pair in body.Split('&', StringSplitOptions.RemoveEmptyEntries))
                {
                    var idx = pair.IndexOf('=');
                    if (idx <= 0) continue;
                    var k = Uri.UnescapeDataString(pair[..idx].Replace('+', ' '));
                    var v = Uri.UnescapeDataString(pair[(idx + 1)..].Replace('+', ' '));
                    fields[k] = v;
                }
            }
            else
            {
                foreach (string? key in context.Request.QueryString.AllKeys)
                {
                    if (!string.IsNullOrEmpty(key))
                        fields[key] = context.Request.QueryString[key] ?? string.Empty;
                }
            }

            var html = "<!doctype html><html><body style='font-family:Segoe UI,sans-serif;background:#0a0a0f;color:#f5f5f7;padding:40px'>"
                     + "<h2>Signed in to A2A Monitor</h2><p>You can close this tab and return to A2A Monitor.</p></body></html>";
            var htmlBytes = Encoding.UTF8.GetBytes(html);
            context.Response.ContentType = "text/html; charset=utf-8";
            context.Response.ContentLength64 = htmlBytes.Length;
            await context.Response.OutputStream.WriteAsync(htmlBytes, ct);
            context.Response.Close();

            if (!fields.TryGetValue("state", out var returnedState) || returnedState != state)
                throw new InvalidOperationException("Login handoff state mismatch.");
            if (!fields.TryGetValue("access_token", out var token) || string.IsNullOrWhiteSpace(token))
                throw new InvalidOperationException("No access token returned by codetether.run.");

            _accessToken = token;
            _refreshToken = fields.TryGetValue("refresh_token", out var rt) && !string.IsNullOrWhiteSpace(rt) ? rt : null;
            if (fields.TryGetValue("api_url", out var apiUrl) && !string.IsNullOrWhiteSpace(apiUrl))
                BaseUrl = apiUrl;

            _authMode = "server";
            _tokenExpiresAt = DateTimeOffset.UtcNow.AddMinutes(30);
            CurrentUser = ParseUserFromJwt(token) ?? new UserSession
            {
                Email = fields.GetValueOrDefault("email", ""),
                Name = fields.GetValueOrDefault("name", "CodeTether User")
            };

            SaveProtectedState();
            IsGuestMode = false;
            IsAuthenticated = true;
        }
        catch (Exception ex)
        {
            ErrorMessage = ex.Message;
            throw;
        }
        finally
        {
            IsLoading = false;
        }
    }

    /// <summary>
    /// Interactive zero-trust Keycloak sign-in using the system browser + PKCE S256 + local loopback listener.
    /// </summary>
    public async Task SignInWithKeycloakAsync(CancellationToken ct = default)
    {
        IsLoading = true;
        ErrorMessage = null;
        try
        {
            var codeVerifier = RandomBase64Url(32);
            var codeChallenge = Base64Url(SHA256.HashData(Encoding.UTF8.GetBytes(codeVerifier)));
            var state = RandomBase64Url(24);
            var nonce = RandomBase64Url(24);

            var port = GetAvailableLoopbackPort();
            var redirectUri = $"http://127.0.0.1:{port}/auth/callback";

            using var listener = new HttpListener();
            listener.Prefixes.Add($"http://127.0.0.1:{port}/auth/");
            listener.Start();

            var authUrl = $"{KeycloakBaseUrl}/auth"
                + $"?client_id={Uri.EscapeDataString(OidcClientId)}"
                + "&response_type=code"
                + $"&redirect_uri={Uri.EscapeDataString(redirectUri)}"
                + $"&scope={Uri.EscapeDataString(OidcScopes)}"
                + $"&state={Uri.EscapeDataString(state)}"
                + $"&nonce={Uri.EscapeDataString(nonce)}"
                + $"&code_challenge={Uri.EscapeDataString(codeChallenge)}"
                + "&code_challenge_method=S256";

            Process.Start(new ProcessStartInfo(authUrl) { UseShellExecute = true });

            var context = await listener.GetContextAsync().WaitAsync(TimeSpan.FromMinutes(3), ct);
            var query = context.Request.QueryString;

            var html = "<!doctype html><html><body style='font-family:Segoe UI,sans-serif;background:#0a0a0f;color:#f5f5f7;padding:40px'>"
                     + "<h2>Signed in to A2A Monitor</h2><p>You can close this browser tab and return to A2A Monitor.</p></body></html>";
            var htmlBytes = Encoding.UTF8.GetBytes(html);
            context.Response.ContentType = "text/html; charset=utf-8";
            context.Response.ContentLength64 = htmlBytes.Length;
            await context.Response.OutputStream.WriteAsync(htmlBytes, ct);
            context.Response.Close();

            var error = query["error"];
            if (!string.IsNullOrEmpty(error))
                throw new InvalidOperationException($"Keycloak sign-in failed: {query["error_description"] ?? error}");

            if (query["state"] != state || string.IsNullOrEmpty(query["code"]))
                throw new InvalidOperationException("Authentication state/code mismatch.");

            await ExchangeOidcTokenAsync(new Dictionary<string, string>
            {
                ["grant_type"] = "authorization_code",
                ["client_id"] = OidcClientId,
                ["code"] = query["code"]!,
                ["redirect_uri"] = redirectUri,
                ["code_verifier"] = codeVerifier
            }, ct);

            _authMode = "oidc";
            SaveProtectedState();
            IsGuestMode = false;
            IsAuthenticated = true;
        }
        catch (Exception ex)
        {
            ErrorMessage = ex.Message;
            throw;
        }
        finally
        {
            IsLoading = false;
        }
    }

    /// <summary>
    /// Fallback email/password login against /v1/auth/login.
    /// </summary>
    public async Task LoginAsync(string email, string password, CancellationToken ct = default)
    {
        IsLoading = true;
        ErrorMessage = null;
        try
        {
            var payload = new
            {
                username = email,
                password,
                device_id = Environment.MachineName,
                device_name = Environment.MachineName,
                device_type = "windows"
            };
            using var content = new StringContent(JsonSerializer.Serialize(payload), Encoding.UTF8, "application/json");
            using var resp = await _http.PostAsync($"{_baseUrl}/v1/auth/login", content, ct);
            var json = await resp.Content.ReadAsStringAsync(ct);

            if (!resp.IsSuccessStatusCode)
                throw new InvalidOperationException($"Sign-in failed (HTTP {(int)resp.StatusCode}).");

            using var doc = JsonDocument.Parse(json);
            var root = doc.RootElement;
            _accessToken = root.GetProperty("access_token").GetString();
            _refreshToken = root.GetProperty("refresh_token").GetString();
            if (root.TryGetProperty("expires_at", out var exp) && DateTimeOffset.TryParse(exp.GetString(), out var dt))
                _tokenExpiresAt = dt;
            if (root.TryGetProperty("session", out var sess))
                CurrentUser = JsonSerializer.Deserialize<UserSession>(sess.GetRawText());

            _authMode = "server";
            SaveProtectedState();
            IsGuestMode = false;
            IsAuthenticated = true;
        }
        catch (Exception ex)
        {
            ErrorMessage = ex.Message;
            throw;
        }
        finally
        {
            IsLoading = false;
        }
    }

    public void EnableGuestMode()
    {
        Session = new();
        _accessToken = _refreshToken = null;
        IsGuestMode = true;
        CurrentUser = null;
        IsAuthenticated = true;
    }

    public async Task RestoreSessionAsync(Func<Task<bool>>? verifyHello = null)
    {
        PersistedAuth? saved;
        try
        {
            var plaintext = _store.Read();
            if (plaintext == null) return;
            saved = JsonSerializer.Deserialize<PersistedAuth>(plaintext);
        }
        catch (Exception ex) when (ex is IOException or CryptographicException or JsonException or UnauthorizedAccessException)
        {
            return;
        }
        if (saved == null || string.IsNullOrWhiteSpace(saved.AccessToken)) return;
        HelloRequired = saved.HelloRequired;
        if (HelloRequired && (verifyHello == null || !await verifyHello())) return;
        if (saved.BaseUrl != null) BaseUrl = saved.BaseUrl;
        _accessToken = saved.AccessToken;
        _refreshToken = saved.RefreshToken;
        _authMode = saved.AuthMode ?? "server";
        _tokenExpiresAt = saved.ExpiresAt;
        CurrentUser = saved.User ?? ParseUserFromJwt(saved.AccessToken);
        IsAuthenticated = true;
    }

    public async Task SetHelloAsync(bool enabled, Func<Task<bool>> verify)
    {
        var session = Session;
        if (!IsAuthenticated || IsGuestMode || !await verify()) return;
        await _refreshLock.WaitAsync();
        try
        {
            if (session != Session || !IsAuthenticated) return;
            SaveProtectedState(enabled);
            HelloRequired = enabled;
        }
        finally { _refreshLock.Release(); }
    }

    internal async Task<string> RecoverAsync(object session, string rejected, bool retry, CancellationToken ct)
    {
        await _refreshLock.WaitAsync(ct);
        try
        {
            if (session != Session || !IsAuthenticated || IsGuestMode)
                throw new OperationCanceledException("The session changed.");
            if (AuthorizationHeader is { } current && current != rejected) return current;
            if (!retry || string.IsNullOrWhiteSpace(_refreshToken))
                throw new SessionRejectedException("Please sign in again.");
            if (_authMode == "oidc")
            {
                await ExchangeOidcTokenAsync(new Dictionary<string, string>
                {
                    ["grant_type"] = "refresh_token",
                    ["client_id"] = OidcClientId,
                    ["refresh_token"] = _refreshToken
                }, ct);
            }
            else
            {
                using var content = new StringContent(
                    JsonSerializer.Serialize(new { refresh_token = _refreshToken }),
                    Encoding.UTF8,
                    "application/json");
                using var resp = await _http.PostAsync($"{_baseUrl}/v1/auth/refresh", content, ct);
                if (resp.StatusCode is HttpStatusCode.Unauthorized or HttpStatusCode.BadRequest)
                    throw new SessionRejectedException("Session expired.");
                resp.EnsureSuccessStatusCode();

                using var doc = JsonDocument.Parse(await resp.Content.ReadAsStringAsync(ct));
                var root = doc.RootElement;
                if (!root.TryGetProperty("access_token", out var token) || string.IsNullOrWhiteSpace(token.GetString()))
                    throw new SessionRejectedException("Please sign in again.");
                _accessToken = token.GetString();
                if (root.TryGetProperty("refresh_token", out var rt) && !string.IsNullOrWhiteSpace(rt.GetString()))
                    _refreshToken = rt.GetString();
                if (root.TryGetProperty("expires_at", out var exp) && DateTimeOffset.TryParse(exp.GetString(), out var dt))
                    _tokenExpiresAt = dt;
                if (root.TryGetProperty("session", out var sess))
                    CurrentUser = JsonSerializer.Deserialize<UserSession>(sess.GetRawText());
            }

            if (string.IsNullOrWhiteSpace(_accessToken))
                throw new SessionRejectedException("Please sign in again.");
            SaveProtectedState();
            return AuthorizationHeader!;
        }
        catch (SessionRejectedException)
        {
            ClearSession();
            SessionExpired?.Invoke();
            throw;
        }
        finally
        {
            _refreshLock.Release();
        }
    }

    public async Task LogoutAsync()
    {
        await _refreshLock.WaitAsync();
        string? revoke;
        try
        {
            revoke = _authMode == "oidc" ? _refreshToken : null;
            ClearSession();
        }
        finally { _refreshLock.Release(); }
        try
        {
            if (!string.IsNullOrEmpty(revoke))
            {
                using var form = new FormUrlEncodedContent(new Dictionary<string, string>
                {
                    ["client_id"] = OidcClientId,
                    ["refresh_token"] = revoke
                });
                await _http.PostAsync($"{KeycloakBaseUrl}/logout", form);
            }
        }
        catch { /* Best-effort remote revoke */ }
    }

    private void ClearSession()
    {
        Session = new();
        if (IsGuestMode)
        {
            IsGuestMode = false;
            IsAuthenticated = false;
            return;
        }
        HelloRequired = false;
        _accessToken = null;
        _refreshToken = null;
        _tokenExpiresAt = null;
        CurrentUser = null;
        IsGuestMode = false;
        IsAuthenticated = false;
        try { _store.Write(null); }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            ErrorMessage = "Windows could not remove the saved session.";
        }
    }

    private async Task ExchangeOidcTokenAsync(Dictionary<string, string> form, CancellationToken ct)
    {
        var tokenUrl = $"{KeycloakBaseUrl}/token";
        string? nonce = null;

        for (var attempt = 0; attempt < 2; attempt++)
        {
            using var req = new HttpRequestMessage(HttpMethod.Post, tokenUrl)
            {
                Content = new FormUrlEncodedContent(form)
            };
            req.Headers.TryAddWithoutValidation("DPoP", CreateDpopProof("POST", tokenUrl, nonce));

            using var resp = await _http.SendAsync(req, ct);
            var body = await resp.Content.ReadAsStringAsync(ct);

            // RFC 9449: Keycloak may challenge with a fresh DPoP-Nonce on first request
            if (attempt == 0 && resp.StatusCode == HttpStatusCode.BadRequest &&
                body.Contains("use_dpop_nonce", StringComparison.OrdinalIgnoreCase) &&
                resp.Headers.TryGetValues("DPoP-Nonce", out var nonces))
            {
                nonce = nonces.FirstOrDefault();
                if (!string.IsNullOrEmpty(nonce)) continue;
            }

            if (resp.StatusCode is HttpStatusCode.BadRequest or HttpStatusCode.Unauthorized)
            {
                var detail = ExtractOidcError(body);
                if (resp.StatusCode == HttpStatusCode.Unauthorized || body.Contains("invalid_grant", StringComparison.OrdinalIgnoreCase))
                    throw new SessionRejectedException("Session expired. Please sign in again.");
                throw new InvalidOperationException($"Keycloak rejected token exchange (HTTP {(int)resp.StatusCode}): {detail}");
            }
            resp.EnsureSuccessStatusCode();

            using var doc = JsonDocument.Parse(body);
            var root = doc.RootElement;
            _accessToken = root.GetProperty("access_token").GetString();
            if (root.TryGetProperty("refresh_token", out var rt) && !string.IsNullOrWhiteSpace(rt.GetString()))
                _refreshToken = rt.GetString();
            var expiresIn = root.TryGetProperty("expires_in", out var exp) ? exp.GetInt32() : 300;
            _tokenExpiresAt = DateTimeOffset.UtcNow.AddSeconds(Math.Max(60, expiresIn));
            if (!string.IsNullOrEmpty(_accessToken))
                CurrentUser = ParseUserFromJwt(_accessToken) ?? CurrentUser;
            return;
        }
    }

    private ECDsa LoadOrCreateDpopKey()
    {
        if (!OperatingSystem.IsWindows()) throw new PlatformNotSupportedException();
        if (_dpopKey is not null) return _dpopKey;
        var key = ECDsa.Create(ECCurve.NamedCurves.nistP256);
        if (File.Exists(_dpopKeyPath))
        {
            try
            {
                var encrypted = File.ReadAllBytes(_dpopKeyPath);
                var pkcs8 = ProtectedData.Unprotect(encrypted, null, DataProtectionScope.CurrentUser);
                key.ImportPkcs8PrivateKey(pkcs8, out _);
                _dpopKey = key;
                return key;
            }
            catch { /* Regenerate if DPAPI blob is corrupt */ }
        }

        var exported = key.ExportPkcs8PrivateKey();
        var protectedBytes = ProtectedData.Protect(exported, null, DataProtectionScope.CurrentUser);
        File.WriteAllBytes(_dpopKeyPath, protectedBytes);
        _dpopKey = key;
        return key;
    }

    private string CreateDpopProof(string htm, string htu, string? nonce = null)
    {
        var key = LoadOrCreateDpopKey();
        var pub = key.ExportParameters(includePrivateParameters: false);

        var header = new Dictionary<string, object>
        {
            ["typ"] = "dpop+jwt",
            ["alg"] = "ES256",
            ["jwk"] = new Dictionary<string, string>
            {
                ["kty"] = "EC",
                ["crv"] = "P-256",
                ["x"] = Base64Url(pub.Q.X!),
                ["y"] = Base64Url(pub.Q.Y!)
            }
        };

        var payload = new Dictionary<string, object>
        {
            ["jti"] = RandomBase64Url(16),
            ["htm"] = htm.ToUpperInvariant(),
            ["htu"] = htu,
            ["iat"] = DateTimeOffset.UtcNow.ToUnixTimeSeconds()
        };
        if (!string.IsNullOrEmpty(nonce))
            payload["nonce"] = nonce;

        var headerB64 = Base64Url(JsonSerializer.SerializeToUtf8Bytes(header));
        var payloadB64 = Base64Url(JsonSerializer.SerializeToUtf8Bytes(payload));
        var signingInput = $"{headerB64}.{payloadB64}";
        var sig = key.SignData(Encoding.UTF8.GetBytes(signingInput), HashAlgorithmName.SHA256, DSASignatureFormat.IeeeP1363FixedFieldConcatenation);
        return $"{signingInput}.{Base64Url(sig)}";
    }

    private static string ExtractOidcError(string body)
    {
        try
        {
            using var doc = JsonDocument.Parse(body);
            var root = doc.RootElement;
            var err = root.TryGetProperty("error", out var e) ? e.GetString() : null;
            var desc = root.TryGetProperty("error_description", out var d) ? d.GetString() : null;
            return string.IsNullOrWhiteSpace(desc) ? (err ?? "unknown_error") : $"{err}: {desc}";
        }
        catch { return body.Length > 160 ? body[..160] : body; }
    }

    private void SaveProtectedState(bool? hello = null)
    {
        var state = new PersistedAuth(_accessToken, _refreshToken, _authMode, _tokenExpiresAt,
            CurrentUser, BaseUrl, hello ?? HelloRequired);
        _store.Write(JsonSerializer.SerializeToUtf8Bytes(state));
    }

    private static UserSession? ParseUserFromJwt(string jwt)
    {
        var parts = jwt.Split('.');
        if (parts.Length < 2) return null;
        try
        {
            var payload = parts[1].Replace('-', '+').Replace('_', '/');
            payload = payload.PadRight(payload.Length + (4 - payload.Length % 4) % 4, '=');
            var bytes = Convert.FromBase64String(payload);
            using var doc = JsonDocument.Parse(bytes);
            var root = doc.RootElement;

            var sub = root.TryGetProperty("sub", out var s) ? s.GetString() ?? "oidc-user" : "oidc-user";
            var email = root.TryGetProperty("email", out var e) ? e.GetString() ?? "" : "";
            var username = root.TryGetProperty("preferred_username", out var u) ? u.GetString() ?? email : email;
            var name = root.TryGetProperty("name", out var n) ? n.GetString() ?? username : username;
            var sid = root.TryGetProperty("sid", out var sidProp) ? sidProp.GetString() ?? Guid.NewGuid().ToString() : Guid.NewGuid().ToString();

            return new UserSession
            {
                UserId = sub,
                TenantId = root.TryGetProperty("tenant_id", out var tenant) && tenant.ValueKind == JsonValueKind.String
                    ? tenant.GetString() : null,
                Email = string.IsNullOrWhiteSpace(email) ? $"{sub}@quantum-forge.io" : email,
                Username = string.IsNullOrWhiteSpace(username) ? sub : username,
                Name = string.IsNullOrWhiteSpace(name) ? sub : name,
                SessionId = sid
            };
        }
        catch { return null; }
    }

    private static int GetAvailableLoopbackPort()
    {
        using var listener = new TcpListener(IPAddress.Loopback, 0);
        listener.Start();
        return ((IPEndPoint)listener.LocalEndpoint).Port;
    }

    private static string RandomBase64Url(int bytes) => Base64Url(RandomNumberGenerator.GetBytes(bytes));
    private static string Base64Url(byte[] data) => Convert.ToBase64String(data).TrimEnd('=').Replace('+', '-').Replace('/', '_');

    private sealed record PersistedAuth(
        string? AccessToken,
        string? RefreshToken,
        string? AuthMode,
        DateTimeOffset? ExpiresAt,
        UserSession? User,
        string? BaseUrl = null,
        bool HelloRequired = false);
}
