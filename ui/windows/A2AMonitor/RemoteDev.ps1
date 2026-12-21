# SSH runs in session 0. Use a limited interactive task for the desktop window.
param(
    [Parameter(Mandatory)]
    [ValidateSet('Start', 'Sync', 'Reload', 'Status', 'Stop', 'Watch')]
    [string]$Action
)
$ErrorActionPreference = 'Stop'
$taskName = 'A2AMonitor-Dev'
$source = Join-Path $PSScriptRoot 'src'
$log = Join-Path $PSScriptRoot 'watch.log'
$window = Join-Path $PSScriptRoot 'window.txt'
$identity = [Security.Principal.WindowsIdentity]::GetCurrent().Name

function Get-DevWindow {
    Get-Process A2AMonitor -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -like "$source\bin\*\Debug\*\A2AMonitor.exe" }
}

if ($Action -eq 'Watch') {
    Set-Location $source
    if (Test-Path "$env:USERPROFILE\.dotnet\dotnet.exe") {
        $env:DOTNET_ROOT = "$env:USERPROFILE\.dotnet"
        $env:PATH = "$env:DOTNET_ROOT;$env:PATH"
    }
    $env:DOTNET_WATCH_SUPPRESS_EMOJIS = '1'
    $env:UseSharedCompilation = 'false'
    $watcher = Start-Process dotnet.exe 'watch --non-interactive' -NoNewWindow -PassThru -RedirectStandardOutput $log -RedirectStandardError "$log.err"
    $lastWindow = ''
    while (!$watcher.HasExited) {
        $app = Get-DevWindow | Where-Object MainWindowHandle -ne 0 | Select-Object -First 1
        if ($app) {
            $info = "PID=$($app.Id) Session=$($app.SessionId) HWND=$($app.MainWindowHandle) Title=$($app.MainWindowTitle)"
            if ($lastWindow -ne $info) {
                $info | Set-Content $window
                $lastWindow = $info
            }
        }
        Start-Sleep -Seconds 1
    }
    exit $watcher.ExitCode
}

$task = Get-ScheduledTask -TaskName $taskName -TaskPath '\' -ErrorAction SilentlyContinue
$arguments = '-NoProfile -NonInteractive -WindowStyle Hidden -File "{0}" Watch' -f $PSCommandPath
if ($task -and ($task.Actions.Arguments -ne $arguments -or $task.Actions.Execute -ne 'powershell.exe')) {
    throw "Another task already owns $taskName"
}

function Stop-DevWatcher {
    # Stop-ScheduledTask alone can orphan dotnet watch and its WinUI child.
    $owner = Get-CimInstance Win32_Process -Filter "Name='powershell.exe'" |
        Where-Object { $_.SessionId -gt 0 -and $_.CommandLine -and $_.CommandLine.TrimEnd().EndsWith($arguments) }
    if (@($owner).Count -ne 1) { throw 'Cannot uniquely identify this desktop watcher' }
    taskkill.exe /PID $owner.ProcessId /T /F | Out-Null
    if ($LASTEXITCODE) { throw 'Could not stop the desktop watcher' }
    for ($i = 0; $i -lt 20; $i++) {
        if ((Get-ScheduledTask -TaskName $taskName -TaskPath '\').State -ne 'Running' -and !(Get-DevWindow)) { return }
        Start-Sleep -Milliseconds 500
    }
    throw 'Previous Debug session is still running'
}

if ($Action -eq 'Status') {
    if (!$task) { throw 'No remote development task registered' }
    Write-Output "$env:COMPUTERNAME $identity $taskName $($task.State)"
    Get-Content $log,"$log.err" -Tail 20 -ErrorAction SilentlyContinue | Where-Object { $_ -notmatch ': warning ' }
    $app = Get-DevWindow
    $ready = Get-Content $window -ErrorAction SilentlyContinue
    if (!$app -or $ready -notmatch "^PID=$($app.Id) ") { throw 'No live Debug window' }
    Write-Output $ready
    exit 0
}
if ($Action -eq 'Stop') {
    if ($task) {
        if ($task.State -eq 'Running') { Stop-DevWatcher }
        Unregister-ScheduledTask -InputObject $task -Confirm:$false
    }
    exit 0
}
if ($Action -ne 'Start' -and !$task) { throw 'Run make windows-start first' }
if (!(Get-Process explorer -IncludeUserName | Where-Object UserName -eq $identity)) {
    throw "Sign in to the Windows desktop as $identity first"
}

$restart = $Action -eq 'Reload'
if ($Action -in 'Start', 'Sync') {
    $stage = Join-Path $PSScriptRoot ([guid]::NewGuid().ToString())
    New-Item -ItemType Directory -Path $stage | Out-Null
    try {
        tar.exe -xzf "$PSScriptRoot\windows-dev.tar.gz" -C $stage
        if ($LASTEXITCODE -or !(Test-Path "$stage\A2AMonitor.csproj")) { throw 'Invalid project upload' }
        $files = Get-ChildItem $stage -File -Recurse | ForEach-Object { $_.FullName.Substring($stage.Length + 1) }
        $previous = Join-Path $PSScriptRoot 'sources.txt'
        $oldFiles = @(Get-Content $previous -ErrorAction SilentlyContinue)
        $removed = $oldFiles | Where-Object { $_ -notin $files }
        $changed = $files | Where-Object {
            !(Test-Path -LiteralPath "$source\$_") -or
                (Get-FileHash -LiteralPath "$stage\$_").Hash -ne (Get-FileHash -LiteralPath "$source\$_").Hash
        }
        # Only existing C# files can use managed hot reload. Stop before copying
        # a mixed batch so XAML and its generated fields are rebuilt together.
        if ($removed -or ($changed | Where-Object { $_ -notin $oldFiles -or $_ -notlike '*.cs' })) {
            $restart = $true
            if ($task.State -eq 'Running') { Stop-DevWatcher }
        }
        foreach ($name in $changed) {
            $to = Join-Path $source $name
            New-Item -ItemType Directory -Force -Path (Split-Path $to) | Out-Null
            Copy-Item -LiteralPath "$stage\$name" -Destination $to
            (Get-Item -LiteralPath $to).LastWriteTimeUtc = [DateTime]::UtcNow
            Write-Output "Updated $name"
        }
        foreach ($name in $removed) {
            if ($name -match '(^|[\\/])\.\.([\\/]|$)|:|^[\\/]') { throw 'Invalid source path' }
            Remove-Item -LiteralPath "$source\$name" -Force
        }
        $files | Set-Content $previous
    } finally {
        Remove-Item -LiteralPath $stage -Recurse -Force
    }
}

if (!$task) {
    $launch = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument $arguments -WorkingDirectory $PSScriptRoot
    $principal = New-ScheduledTaskPrincipal -UserId $identity -LogonType Interactive -RunLevel Limited
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero)
    $task = Register-ScheduledTask -TaskName $taskName -Action $launch -Principal $principal -Settings $settings
}
if ($task.State -eq 'Running' -and $Action -eq 'Reload') {
    Stop-DevWatcher
} elseif ($task.State -eq 'Running' -and $Action -eq 'Sync' -and !$restart) {
    exit 0
}
$launchTime = [DateTime]::UtcNow
if ($restart -or $task.State -ne 'Running') {
    Set-Content $window ''
    Start-ScheduledTask -InputObject $task
}
for ($i = 0; $i -lt 90; $i++) {
    Start-Sleep -Seconds 1
    $app = Get-DevWindow
    $ready = Get-Content $window -ErrorAction SilentlyContinue
    if ($app -and $ready -match "^PID=$($app.Id) ") {
        Write-Output "$env:COMPUTERNAME $identity $ready"
        exit 0
    }
    # Return control to the sync loop as soon as this build starts waiting for a fix.
    if ((Get-Item $log -ErrorAction SilentlyContinue).LastWriteTimeUtc -ge $launchTime -and
        (Get-Content $log -Tail 3 -ErrorAction SilentlyContinue) -match 'Waiting for a file to change before restarting') { break }
    if ((Get-ScheduledTask -TaskName $taskName -TaskPath '\').State -ne 'Running') { break }
}
Get-Content $log,"$log.err" -Tail 20 -ErrorAction SilentlyContinue
throw 'No Debug window confirmed. Check make windows-status.'
