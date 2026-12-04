# FOS_FORCESHOWHIDDEN: the dialog's list shows a hidden file whatever the picker's own setting
# says; without the bit the same file is not there (the list is empty). The file is picked by a
# click on the list's first row, so the answer proves what was shown. Posted keys + a click.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'hidden'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null

if (-not (Test-DesktopAvailable)) {
    Skip-Smoke -Name $name -Reason 'no interactive desktop (the listed file is picked with a pointer click)'
}

$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null
$dir = Join-Path $workspace 'hid'
New-Item -ItemType Directory -Path $dir -Force | Out-Null
$file = Join-Path $dir 'hidden.md'
[System.IO.File]::WriteAllText($file, 'hidden')
& attrib.exe +h $file | Out-Null
$isHidden = ((Get-Item -LiteralPath $file -Force).Attributes -band [System.IO.FileAttributes]::Hidden) -ne 0
$skipReason = $null
if (-not $isHidden) { $skipReason = 'the hidden attribute could not be set' }
$probe = $null
$lastLog = ''
$pickerPid = 0

function Invoke-OpenFirstRow {
    param($Probe, [string]$Tag)
    Start-Sleep -Milliseconds 1200
    Invoke-PickerClick -Hwnd $Probe.Hwnd -X 389 -Y 170 -SettleMs 600
    Invoke-PickerKey -Hwnd $Probe.Hwnd -Vk 0x0D
}

try {
    if (-not $skipReason) {
        Write-Host '--- FOS_FORCESHOWHIDDEN: the hidden file is listed and picked ---'
        $probe = Start-ProbePicker -Arguments @('--plain', '--force-show-hidden', "--folder=$dir") -Tag 'hidden-force'
        $lastLog = $probe.LogPath
        if (-not $probe.Found) {
            Add-SmokeFailure 'no picker for the forced-hidden case'
        } else {
            $pickerPid = $probe.Picker.Id
            Invoke-OpenFirstRow -Probe $probe -Tag 'force'
            [void](Wait-Until -TimeoutSeconds 10 -Condition { $probe.Probe.HasExited })
            $text = Get-ProbeLog -Path $probe.LogPath
            [void](Assert-Contains -Text $text -Needle 'Show -> Ok' -Label 'the hidden file is picked')
            [void](Assert-Contains -Text $text -Needle "result: $file" -Label 'FOS_FORCESHOWHIDDEN showed the hidden file')
            Stop-ProbePicker -Probe $probe
            $probe = $null
        }

        Write-Host '--- without the bit: the hidden file is not in the list ---'
        $probe = Start-ProbePicker -Arguments @('--plain', "--folder=$dir") -Tag 'hidden-off'
        $lastLog = $probe.LogPath
        if (-not $probe.Found) {
            Add-SmokeFailure 'no picker for the hidden-off case'
        } else {
            $pickerPid = $probe.Picker.Id
            Invoke-OpenFirstRow -Probe $probe -Tag 'off'
            Start-Sleep -Milliseconds 1000
            $probe.Probe.Refresh()
            [void](Assert-True -Condition (-not $probe.Probe.HasExited) -Label 'a hidden file is not picked without the bit')
            $text = Get-ProbeLog -Path $probe.LogPath
            [void](Assert-NotContains -Text $text -Needle 'Show -> Ok' -Label 'nothing was answered')
            Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x1B
            [void](Wait-Until -TimeoutSeconds 10 -Condition { $probe.Probe.HasExited })
            Stop-ProbePicker -Probe $probe
            $probe = $null
        }
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    if ($probe) { Stop-ProbePicker -Probe $probe }
    if ($global:SmokeFailures -gt 0) { Show-SmokeDiagnostics -PickerProcessId $pickerPid -ProbeLogPath $lastLog }
    Remove-SmokeWorkspace -Path $workspace
}

if ($skipReason) { Skip-Smoke -Name $name -Reason $skipReason }
Complete-Smoke -Name $name
