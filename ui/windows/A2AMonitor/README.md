# A2A Monitor for Windows (Native C# / WinUI 3 / .NET 9)

Native Windows 11/10 desktop client for the CodeTether A2A control plane (`https://api.codetether.run`), sharing the exact same server-backed workers, workspaces, tasks, work sessions, and live SSE activity stream as the Web UI and iOS `A2AMonitor`.

## Features

- **Zero-Trust Keycloak OIDC (PKCE S256)** via system browser + loopback callback (`http://127.0.0.1:<port>/auth/callback`) with **Windows DPAPI** (`ProtectedData`) encrypted token storage and offline session preservation.
- **Unified Web · iOS · Windows State**: Syncs `/v1/agent/workers`, `/v1/agent/workspaces`, `/v1/agent/tasks`, and `/v1/monitor/stream` SSE so tasks and sessions started on any device appear everywhere.
- **Live Mid-Turn Steering & Mid-Turn Model Switching**: Steer an active agent live (`POST /v1/monitor/intervene`) and change models without waiting for the current turn to finish.
- **Inline Sandboxed `WebView2` HTML/SVG/JS Preview**: Automatically extracts fenced HTML, SVG, CSS, and JavaScript blocks from agent replies and renders/executes them inline with console capture.
- **WCAG AA High-Contrast Dark UI**: Matches the iOS `A2AMonitor` obsidian design system with keyboard accessibility and AutomationProperties labels.

## Build on Windows

Requires **Windows 10/11** and **.NET 9 SDK** (`winget install Microsoft.DotNet.SDK.9`):

```powershell
cd ui\windows\A2AMonitor
dotnet build A2AMonitor\A2AMonitor.csproj -c Release -p:Platform=x64
dotnet publish A2AMonitor\A2AMonitor.csproj -c Release -r win-x64 --self-contained true -p:Platform=x64 -o publish\win-x64
```

Or trigger the **Build Windows A2A Monitor** workflow in `.github/workflows/windows-a2amonitor.yml` to download a self-contained `win-x64` build artifact.
