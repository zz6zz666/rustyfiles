# FOS_ALLOWMULTISELECT (Ctrl+A selects the folder's files and Open answers all of them) and a
# folder dialog (--pick-folder: Down picks the folder, Open answers it). Both use pointer input,
# so the scenario SKIPs on a desktop without a usable interactive front.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'multi'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null

if (-not (Test-DesktopAvailable)) {
    Skip-Smoke -Name $name -Reason 'no interactive desktop (these phases click the list and Open)'
}

$workspace = New-SmokeWorkspace -Name $name
$multiDir = Join-Path $workspace 'multi'
$folderBase = Join-Path $workspace 'folders'
$subFolder = Join-Path $folderBase 'SubFolder'
New-Item -ItemType Directory -Path $multiDir, $subFolder -Force | Out-Null
foreach ($file in @('a.txt', 'b.txt', 'c.txt')) {
    Set-Content -LiteralPath (Join-Path $multiDir $file) -Value $file
}
New-IsolatedConfig -Workspace $workspace | Out-Null

$active = $null
$lastPickerId = 0
$lastMultiLog = ''
$skipped = 0

function Start-ClickProbe {
    param([string[]]$Arguments, [string]$Tag)
    $p = Start-ProbePicker -Arguments $Arguments -Tag "multi-$Tag"
    $script:lastMultiLog = $p.LogPath
    if (-not $p.Found) { Stop-ProbePicker -Probe $p; return $null }
    $script:lastPickerId = $p.Picker.Id
    Start-Sleep -Milliseconds 2800
    if (-not (Set-PickerForeground -Hwnd $p.Hwnd -TimeoutSeconds 5 -ClickInert)) {
        Stop-ProbePicker -Probe $p
        return $null
    }
    return $p
}

try {
    Write-Host '--- multi-select: Ctrl+A then Open answers three files ---'
    $active = Start-ClickProbe -Arguments @('--multi', '--probe-window', "--folder=$multiDir") -Tag 'files'
    if ($null -eq $active) {
        $skipped++
    } else {
        # The list's first row (focus and a selection), then Ctrl+A.
        Invoke-PickerClick -Hwnd $active.Hwnd -X 389 -Y 189 -SettleMs 500
        $ctrlScan = [byte][RfSmoke]::MapVirtualKeyW(0x11, 0)
        $aScan = [byte][RfSmoke]::MapVirtualKeyW(0x41, 0)
        [RfSmoke]::keybd_event(0x11, $ctrlScan, 0, [UIntPtr]::Zero)
        [RfSmoke]::keybd_event(0x41, $aScan, 0, [UIntPtr]::Zero)
        [RfSmoke]::keybd_event(0x41, $aScan, 2, [UIntPtr]::Zero)
        [RfSmoke]::keybd_event(0x11, $ctrlScan, 2, [UIntPtr]::Zero)
        Start-Sleep -Milliseconds 600

        # `IOleWindow::GetWindow`: this probe calls Show(None), so the opening event has no
        # owner window; once the picker exists and the selection moves, it is the picker's own
        # window (another process).
        $windows = Get-ProbeLog -Path $active.LogPath
        [void](Assert-Match -Text $windows -Regex 'window hwnd=0 pid=0 thread=0 live=false' -Label 'GetWindow in the opening event is null when Show has no owner')
        [void](Assert-Match -Text $windows -Regex "window hwnd=\d+ pid=$($active.Picker.Id) \S+ live=true" -Label 'GetWindow after the picker appears is its own window')

        Invoke-PickerClickCorner -Hwnd $active.Hwnd -Right 192 -Bottom 42 -SettleMs 700    # Open
        [void](Wait-Until -TimeoutSeconds 10 -Condition { $active.Probe.HasExited })
        $text = Get-ProbeLog -Path $active.LogPath
        [void](Assert-Contains -Text $text -Needle 'Show -> Ok' -Label 'the multi-select dialog answered')
        $dllLog = Get-DialogLog -ProcessId $active.Probe.Id
        [void](Assert-Contains -Text $dllLog -Needle 'picked 3 item(s)' -Label 'the answer has all three files (picked 3 item(s))')
        Stop-ProbePicker -Probe $active
        $active = $null
    }

    Write-Host '--- folder dialog: Down picks SubFolder and Open answers it ---'
    $active = Start-ClickProbe -Arguments @('--pick-folder', "--folder=$folderBase") -Tag 'folder'
    if ($null -eq $active) {
        $skipped++
    } else {
        Invoke-PickerKey -Hwnd $active.Hwnd -Vk 0x28 -Extended    # Down: the first folder
        Invoke-PickerClickCorner -Hwnd $active.Hwnd -Right 192 -Bottom 42 -SettleMs 700    # Open
        [void](Wait-Until -TimeoutSeconds 10 -Condition { $active.Probe.HasExited })
        $text = Get-ProbeLog -Path $active.LogPath
        [void](Assert-Contains -Text $text -Needle 'Show -> Ok' -Label 'the folder dialog answered')
        [void](Assert-Match -Text $text -Regex 'result: .*\\SubFolder\r?$' -Label 'the answer is the selected folder (SubFolder)')
        Stop-ProbePicker -Probe $active
        $active = $null
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    if ($active) { Stop-ProbePicker -Probe $active }
    if ($global:SmokeFailures -gt 0) { Show-SmokeDiagnostics -PickerProcessId $lastPickerId -ProbeLogPath $lastMultiLog }
    Remove-SmokeWorkspace -Path $workspace
}

if ($global:SmokeFailures -gt 0) { Complete-Smoke -Name $name }
if ($skipped -gt 0) { Skip-Smoke -Name $name -Reason "the desktop did not give the picker the foreground ($skipped phase(s))" }
Complete-Smoke -Name $name
