# OnControlActivating from the pointer, not the keyboard: clicking an app's edit box is its
# field taking the keyboard, and opening a menu with the mouse is the control activating. Needs
# an interactive desktop (cursor + injected clicks).
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'mouse'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null

if (-not (Test-DesktopAvailable)) {
    Skip-Smoke -Name $name -Reason 'no interactive desktop (pointer input needs one)'
}

$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null
$folder = Join-Path $workspace 'folder'
New-Item -ItemType Directory -Path $folder -Force | Out-Null

<#
One phase: a Save dialog with one control, an activation click on an inert spot, then a click
at (X, Y) in client logical pixels. Returns the probe output and the picker PID.

With -ScanY, X is fixed and Y walks a range of candidate rows until the control's
OnControlActivating appears. The band's height depends on the footer's rows (the file-type row
was added after the original coordinates were measured), so a fixed point goes stale when the
footer changes; the scan checks where the control actually is instead.
#>
function Invoke-MousePhase {
    param([string]$Only, [int]$X, [int]$Y, [int]$Event, [string]$Tag, [switch]$ScanY)

    $probe = Start-ProbePicker -Arguments @('--save', "--folder=$folder", "--only=$Only") -Tag "mouse-$Tag"
    try {
        if (-not $probe.Found) { return $null }
        # The window must be drawn before a click can hit its controls.
        Start-Sleep -Milliseconds 2000
        Invoke-PickerClickRaw -Hwnd $probe.Hwnd -X 120 -Y 40 -SettleMs 400
        $log = ''
        $ys = if ($ScanY) { 440..610 | Where-Object { $_ % 10 -eq 0 } } else { @($Y) }
        foreach ($candidate in $ys) {
            Invoke-PickerClick -Hwnd $probe.Hwnd -X $X -Y $candidate -SettleMs 300
            $probe.Probe.Refresh()
            if ($probe.Probe.HasExited) { break }
            $log = Get-ProbeLog -Path $probe.LogPath
            if ($log -match "event OnControlActivating id=$Event") { break }
        }
        return [pscustomobject]@{
            Log      = $log
            PickerId = $probe.Picker.Id
        }
    } finally {
        Stop-ProbePicker -Probe $probe
    }
}

try {
    # (the control panel's places: the same 1100 x 700 logical dialog the per-control
    # screenshots measured. The edit box's row is scanned because the footer's rows decide the
    # band's height.)
    $edit = Invoke-MousePhase -Only 'edit' -X 147 -Y 0 -Event 14 -Tag 'edit' -ScanY
    $menu = Invoke-MousePhase -Only 'menu' -X 782 -Y 658 -Event 15 -Tag 'menu'

    if ($null -eq $edit -or $null -eq $menu) {
        Add-SmokeFailure 'no picker window for the edit or menu phase'
    } else {
        [void](Assert-Contains -Text $edit.Log -Needle 'event OnControlActivating id=14' -Label 'clicking the edit box is its field taking the keyboard (OnControlActivating 14)')
        [void](Assert-Contains -Text $menu.Log -Needle 'event OnControlActivating id=15' -Label 'opening the menu with the mouse tells the app (OnControlActivating 15)')
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    Remove-SmokeWorkspace -Path $workspace
}

Complete-Smoke -Name $name
