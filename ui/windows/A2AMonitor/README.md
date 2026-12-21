# A2A Monitor for Windows (Native C# / WinUI 3 / .NET 9)

Native Windows 11/10 desktop client for the CodeTether A2A control plane (`https://api.codetether.run`), sharing the exact same server-backed workers, workspaces, tasks, work sessions, and live SSE activity stream as the Web UI and iOS `A2AMonitor`.

## Features

- **Zero-Trust Keycloak OIDC (PKCE S256)** via system browser + loopback callback (`http://127.0.0.1:<port>/auth/callback`) with **Windows DPAPI** (`ProtectedData`) encrypted token storage and offline session preservation.
- **Unified Web · iOS · Windows State**: Syncs `/v1/agent/workers`, `/v1/agent/workspaces`, `/v1/agent/tasks`, and `/v1/monitor/stream` SSE so tasks and sessions started on any device appear everywhere.
- **Live Mid-Turn Steering & Mid-Turn Model Switching**: Steer an active agent live (`POST /v1/monitor/intervene`) and change models without waiting for the current turn to finish.
- **Inline Sandboxed `WebView2` HTML/SVG/JS Preview**: Automatically extracts fenced HTML, SVG, CSS, and JavaScript blocks from agent replies and renders/executes them inline with console capture.
- **WCAG AA High-Contrast Dark UI**: Matches the iOS `A2AMonitor` obsidian design system with keyboard accessibility and AutomationProperties labels.

## Sign-in and Windows Hello

When several API calls return HTTP 401 together, the app attempts to renew the
session and retries each affected read once. It never automatically repeats a
message or task action. If renewal is rejected, missing or followed by another
401, the sign-in screen opens. A network outage leaves the saved session intact.

On Windows 11, sign in and choose **Enable Windows Hello** in the navigation
pane. Confirm the Windows prompt. The next time you open the app, choose
**Unlock with Windows Hello** or sign in again. Canceling verification leaves
the saved session locked. To restore automatic sign-in, choose **Disable
Windows Hello** and verify again. Sign Out removes the saved session.

This is an app-level check before restoring a DPAPI-protected session.
CodeTether still validates the session on the server. Windows Hello uses
the [desktop verification prompt](https://learn.microsoft.com/en-us/uwp/api/windows.security.credentials.ui.userconsentverifier).

## Tasks and chat

**Tasks** searches, sorts and pages through the current response from
`GET /v1/agent/tasks`. The range counts the rows returned by the API. Expand
a row to play or seek through session messages, inspect tool calls under
**Sub-actions**, or open **Chat**. If history is unavailable, the row shows the
task record and available output. Follow-ups require a workspace and session.
Otherwise **New chat** opens a dialog to choose an agent and project.

**Sub-actions** merges task-specific steps and tool calls from Project Bus,
recorded task output and explicitly attributed session entries. A count such
as **3+** means three actions are visible and the total is unconfirmed.
Use **Load more** for another page or **Refresh** to reconnect. A blank
count means no actions have arrived and the API has not confirmed zero.
Older servers can supply tool activity without a complete count.

The Windows client requests `/v1/agent/models` with the signed-in account.
**Default** marks the API's declared model when present in that list. Choose a
model explicitly if no default is available. In **Chat**, an override applies
to subsequent turns in that session. Changing it does not rerun an existing
task or change provider credentials. The API and worker determine which models
can execute. The session cache is partitioned by server, tenant claim and user.
Older unpartitioned files remain on disk. Server tasks repopulate the list.

Run `dotnet run --project ui/windows/A2AMonitor/ContractTests` from the
repository root for priority, paging, replay and model selection tests.
For a read-only desktop check, sign in to the Debug app and open the first
Tasks page with at least 11 rows and an empty search. Run
`powershell.exe -NoProfile -File .\ui\windows\A2AMonitor\ContractTests\TaskGrid.Smoke.ps1`
from the repository root on Windows. The check changes pages and filters,
expands a row and visits each tab without submitting a message or task action.
Pass `-CheckModelDefault` with a session-capable agent online to verify the
New Work Session dialog selects the declared default and dismiss the dialog.
Use `-CheckSessionOnly` to check the current sign-in or unlock screen or the
Windows Hello setting without interacting with the session.

## Develop on Windows with Hot Reload

### Launch on a remote Windows desktop from Linux

Run `make dev-windows` at the repository root. It opens **A2A Monitor (Debug)**
on the signed-in user's Windows desktop, prints its process ID and window handle,
and watches local saves. The Debug title reports the task count after a refresh.
The installed app and the Debug app share the user's normal sign-in and API.

On a new checkout, configure the SSH destination once with
`git config --local codetether.windowsSSH user@host`, or pass `WINDOWS_SSH=user@host`
to Make. The Linux host needs Bash, GNU Make, OpenSSH, tar and inotify-tools.
Verify the host key and configure noninteractive SSH access first. Windows needs
OpenSSH with the default cmd shell, PowerShell 5.1 with permission to run the
project script and register tasks, tar, and the .NET 9 SDK. The workflow prefers
`%USERPROFILE%\.dotnet` when present. Sign in to the desktop as the SSH user.

The workflow copies project sources to `%USERPROFILE%\A2AMonitor-dev\src`
and runs `dotnet watch` through the on-demand, limited **A2AMonitor-Dev**
scheduled task. Edit the Linux checkout. Local changes replace the corresponding
remote copies, including removal of previously synced files. Existing C# files
use Hot Reload. XAML, assets, project changes, and file additions or removals
restart the Debug process and discard unsaved UI state.

| Command | Effect |
| --- | --- |
| `make windows-start` | Upload once and confirm the desktop window |
| `make windows-sync` | Retry the upload after a connection or save error |
| `make windows-status` | Show recent watcher output and verify the live window |
| `make windows-reload` | Restart the Debug app using the last synced files |
| `make windows-stop` | Stop the developer process tree and unregister its task |

Stop the Linux sync with **Ctrl+C** before `make windows-stop`. Closing the app
alone leaves the watcher running. If the build fails, correct the reported
error and save again.

### Work directly on Windows

Use a Windows checkout and the .NET 9 SDK (`winget install Microsoft.DotNet.SDK.9`).
Run one development session at a time. These commands launch only the native
client, which uses its usual saved sign-in and server settings.

### Edit XAML in place with Visual Studio

Open [A2AMonitor.sln](A2AMonitor.sln) in Visual Studio with WinUI development
tools installed. Choose **Debug**, **x64** or **ARM64**, and **A2AMonitor
(Unpackaged)**. Press **F5**. With [XAML Hot Reload](https://learn.microsoft.com/en-us/visualstudio/xaml-tools/xaml-hot-reload)
enabled, change the visible login heading in `MainWindow.xaml` and save.
Check that the heading updates and text typed into the email box stays in place.
Use **Ctrl+Shift+F5** for a full restart when an edit requires it.

### Watch from PowerShell or VS Code

For automatic rebuild and relaunch on XAML, C#, asset or manifest changes,
run this from the repository root in Windows PowerShell.

```powershell
cd ui\windows\A2AMonitor\A2AMonitor
dotnet watch --no-hot-reload
```

For [C# Hot Reload](https://learn.microsoft.com/en-us/dotnet/core/tools/dotnet-watch)
run `dotnet watch` in the same project directory. Supported method changes take
effect on the next call. Press **Ctrl+R** in the terminal to rebuild and restart
for XAML or startup changes. **Ctrl+C** stops either watcher.

In VS Code on Windows, open the repository root and use **Terminal → Run Task**
to select **Windows UI: Restart on save (XAML and C#)** or **Windows UI: Hot Reload C#**.
The C# task automatically accepts restarts for unsupported edits. A restart
discards unsaved UI state.

To check the loop, run `dotnet watch --list` and verify all XAML files appear
with no `bin` or `obj` outputs. In restart mode, change the heading, save, and
check that the app reopens with the new text. If a build fails, correct the
error and save again. For a shared drive that misses saves, set
`$env:DOTNET_USE_POLLING_FILE_WATCHER = '1'` before starting the watcher.

## Build on Windows

Requires **Windows 10/11** and **.NET 9 SDK** (`winget install Microsoft.DotNet.SDK.9`):

```powershell
cd ui\windows\A2AMonitor
dotnet build A2AMonitor\A2AMonitor.csproj -c Release -p:Platform=x64
dotnet publish A2AMonitor\A2AMonitor.csproj -c Release -r win-x64 --self-contained true -p:Platform=x64 -o publish\win-x64
```

Or trigger the **Build Windows A2A Monitor** workflow in `.github/workflows/windows-a2amonitor.yml` to download a self-contained `win-x64` build artifact.
