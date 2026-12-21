# Run on the signed-in desktop with the Debug app on Tasks and at least 11 rows.
# Exercise the read-only controls only. Do not log task names or messages.
using namespace System.Windows.Automation
param([ValidateRange(1, 10)][int]$RowsToCheck = 1, [string]$Filter = '', [switch]$CheckModelDefault,
      [switch]$CheckSessionOnly)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$log = Join-Path $PSScriptRoot 'TaskGrid.Smoke.log'
Set-Content $log 'Starting task grid checks'
function Find-Control($property, $value) {
    $condition = [PropertyCondition]::new($property, $value)
    $root.FindFirst([TreeScope]::Descendants, $condition)
}
function Find-ById($id) {
    Find-Control ([AutomationElement]::AutomationIdProperty) $id
}
function Invoke-Page($name) {
    $button = Find-Control ([AutomationElement]::NameProperty) $name
    if (!$button -or !$button.Current.IsEnabled) { throw "Missing or disabled $name" }
    $button.GetCurrentPattern([InvokePattern]::Pattern).Invoke()
    Start-Sleep -Milliseconds 450
}
function Select-Tab($id) {
    $tab = Find-ById $id
    if (!$tab) { throw "Missing $id" }
    $tab.GetCurrentPattern([SelectionItemPattern]::Pattern).Select()
    Start-Sleep -Milliseconds 300
}
try {
    $apps = @(Get-Process A2AMonitor | Where-Object { $_.MainWindowTitle -like 'A2A Monitor (Debug)*' })
    if ($apps.Count -ne 1) { throw 'Expected one interactive Debug window' }
    $root = [AutomationElement]::FromHandle($apps[0].MainWindowHandle)
    if ($CheckSessionOnly) {
        if (Find-ById CopyBannerErrorButton) { throw 'An API error banner is visible' }
        if (Find-ById KeycloakSignInButton) {
            if (Find-ById UnlockButton) { Add-Content $log 'Windows Hello unlock offered' }
            elseif ((Find-ById LoginNotice).Current.Name -like '*session expired*') { Add-Content $log 'Session expired, sign-in offered' }
            else { Add-Content $log 'Sign-in offered' }
        } elseif (Find-ById HelloButton) {
            Add-Content $log 'Authenticated shell with Windows Hello setting'
        } else { throw 'No supported authentication state detected' }
        exit 0
    }
    $range = (Find-ById TaskRange).Current.Name
    if (!$range) { throw 'Missing task range' }
    Add-Content $log "Initial page $range"
    Invoke-Page 'Next page'
    if ((Find-ById TaskRange).Current.Name -eq $range) { throw 'Page did not change' }
    Invoke-Page 'Previous page'
    if ((Find-ById TaskRange).Current.Name -ne $range) { throw 'Previous page did not restore the range' }
    Add-Content $log 'Paging passed'
    $search = (Find-ById TaskSearch).GetCurrentPattern([ValuePattern]::Pattern)
    if ($search.Current.Value) { throw 'Clear the search before testing' }
    $restoreSearch = $true
    $search.SetValue([guid]::NewGuid().ToString())
    Start-Sleep -Milliseconds 300
    if ((Find-ById TaskRange).Current.Name -ne '0 results') { throw 'Search did not clear rows' }
    $search.SetValue($Filter)
    Start-Sleep -Milliseconds 400
    Add-Content $log ("Filter passed: " + (Find-ById TaskRange).Current.Name)
    if ($Filter -and (Find-ById TaskRange).Current.Name -eq '0 results') { exit 0 }
    $rows = Find-ById TasksListView
    if (!$rows) { $rows = $root }
    $condition = [PropertyCondition]::new([AutomationElement]::IsTogglePatternAvailableProperty, $true)
    $buttons = $rows.FindAll([TreeScope]::Descendants, $condition) | Where-Object { $_.Current.ClassName -eq 'ToggleButton' }
    if (!$buttons) { throw 'No expandable task rows' }
    foreach ($row in ($buttons | Select-Object -First $RowsToCheck)) {
      $toggle = $row.GetCurrentPattern([TogglePattern]::Pattern)
      $toggle.Toggle()
      Start-Sleep -Milliseconds 600
      try {
        if (!(Find-ById Timeline)) { throw 'No expanded timeline' }
        for ($i = 0; $i -lt 65 -and !(Find-ById Refresh).Current.IsEnabled; $i++) { Start-Sleep -Seconds 1 }
        if (!(Find-ById Refresh).Current.IsEnabled) { throw 'Detail request did not finish' }
        Add-Content $log ("Replay position " + (Find-ById Progress).Current.Name)
        $notice = (Find-ById Notice).Current.Name
        if (Find-ById Feedback) { throw 'Detail request returned an error' }
        if ($notice -match 'Codex disabled on worker . ([\w.-]+) . requested ([\w./-]+) . resolved ([\w./-]+)') {
            Add-Content $log "Provider disabled for agent=$($Matches[1]) requested=$($Matches[2]) resolved=$($Matches[3])"
            if ((Find-ById Identity).Current.Name -match '^Task ([a-zA-Z0-9_-]+) ') { Add-Content $log "Task ID $($Matches[1])" }
        }
        foreach ($known in @('No linked session', 'Session history unavailable', 'Task output unavailable', 'Invalid task output', 'Invalid session history')) {
            if ($notice -like "*$known*") { Add-Content $log $known }
        }
        if ($notice -match 'status code.*?([45]\d\d)') { Add-Content $log "HTTP $($Matches[1])" }
        if ((Find-ById Play).Current.IsEnabled) {
            (Find-ById Play).GetCurrentPattern([InvokePattern]::Pattern).Invoke()
            Start-Sleep -Milliseconds 300
            if ((Find-ById Progress).Current.Name -notlike '1 /*') { throw 'Replay did not rewind' }
            Add-Content $log 'Playback passed'
        }
        Select-Tab ActionsTab
        $caption = (Find-ById ActionsTab).Current.Name
        Add-Content $log ("Actions tab " + $caption)
        if ($caption -eq 'Sub-actions (0)' -and $notice -like '*Task output unavailable*') {
            throw 'Unavailable task output presented as zero actions'
        }
        if ($caption -match '\(([1-9][0-9]*)\+?\)' -and (Find-ById Progress).Current.Name -eq '0 / 0') {
            throw 'Counted actions without a timeline'
        }
        Select-Tab ChatTab
        if (!(Find-ById Draft).Current.IsEnabled) { throw 'Expected a chat composer' }
        Add-Content $log ('Chat composer available: ' + (Find-ById Send).Current.Name)
        Select-Tab ReplayTab
        if (!(Find-ById Position)) { throw 'Missing replay controls' }
      } finally {
        if ($toggle.Current.ToggleState -eq [ToggleState]::On) { $toggle.Toggle() }
      }
    }
    if ($CheckModelDefault) {
        $search.SetValue('')
        $restoreSearch = $false
        $nav = Find-Control ([AutomationElement]::NameProperty) 'Chat'
        $nav.GetCurrentPattern([SelectionItemPattern]::Pattern).Select()
        Start-Sleep -Milliseconds 500
        try {
            (Find-ById NewSessionButton).GetCurrentPattern([InvokePattern]::Pattern).Invoke()
            for ($i = 0; $i -lt 70 -and !(Find-ById CloseButton); $i++) { Start-Sleep -Milliseconds 500 }
            if (!(Find-ById CloseButton)) { throw 'No new session dialog' }
            try {
                $model = Find-Control ([AutomationElement]::NameProperty) 'Account model'
                if (!$model) { throw 'Account model picker unavailable. Check online agents.' }
                $selected = $model.GetCurrentPattern([SelectionPattern]::Pattern).Current.GetSelection()
                if ($selected.Count -ne 1 -or $selected[0].Current.Name -notlike 'Default *') {
                    throw 'No declared model default selected'
                }
                Add-Content $log 'Account default selected'
            } finally {
                (Find-ById CloseButton).GetCurrentPattern([InvokePattern]::Pattern).Invoke()
                Start-Sleep -Milliseconds 400
            }
        } finally {
            $tasks = Find-Control ([AutomationElement]::NameProperty) 'Tasks'
            $tasks.GetCurrentPattern([SelectionItemPattern]::Pattern).Select()
        }
    }
    Add-Content $log 'Passed'
} catch {
    Add-Content $log "Failed at line $($_.InvocationInfo.ScriptLineNumber): $($_.Exception.Message)"
    exit 1
} finally {
    if ($restoreSearch -and !$search.Current.IsReadOnly) { $search.SetValue('') }
}
