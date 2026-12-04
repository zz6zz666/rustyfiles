# FOS_CREATEPROMPT's question comes after OnFileOk, as in Windows' dialog: an app that refuses
# the pick in OnFileOk (S_FALSE) keeps the dialog open and its create question is never shown.
# The probe refuses with --refuse-ok; the picker's log must have no "create prompt" line.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'create-order'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null
$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null
$dir = Join-Path $workspace 'order'
New-Item -ItemType Directory -Path $dir -Force | Out-Null
$target = Join-Path $dir 'not-there.txt'
$probe = $null
$lastLog = ''
$pickerPid = 0

try {
    Write-Host '--- OnFileOk refuses: no create question, the dialog stays ---'
    $probe = Start-ProbePicker -Arguments @('--plain', '--save', '--create-prompt', '--refuse-ok', "--name=$target", "--folder=$dir") -Tag 'create-order'
    $lastLog = $probe.LogPath
    if (-not $probe.Found) {
        Add-SmokeFailure 'the picker window did not appear'
    } else {
        $pickerPid = $probe.Picker.Id
        Start-Sleep -Milliseconds 1200
        Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x0D   # Enter on the name box: Save
        Start-Sleep -Milliseconds 1500
        $probe.Probe.Refresh()
        $text = Get-ProbeLog -Path $probe.LogPath
        $pickerLog = Get-DialogLog -ProcessId $probe.Picker.Id
        [void](Assert-Contains -Text $text -Needle 'event OnFileOk' -Label 'the app is asked in OnFileOk')
        [void](Assert-NotContains -Text $pickerLog -Needle 'create prompt' -Label 'a refused OnFileOk shows no create question')
        [void](Assert-True -Condition (-not $probe.Probe.HasExited) -Label 'the refused pick keeps the dialog open')
        [void](Assert-NotContains -Text $text -Needle 'Show -> Ok' -Label 'the pick was not answered')
        Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x1B   # Escape: cancel
        [void](Wait-Until -TimeoutSeconds 10 -Condition { $probe.Probe.HasExited })
        $text = Get-ProbeLog -Path $probe.LogPath
        [void](Assert-Contains -Text $text -Needle 'Show -> Error' -Label 'cancelling the dialog answers cancelled')
        Stop-ProbePicker -Probe $probe
        $probe = $null
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    if ($probe) { Stop-ProbePicker -Probe $probe }
    if ($global:SmokeFailures -gt 0) { Show-SmokeDiagnostics -PickerProcessId $pickerPid -ProbeLogPath $lastLog }
    Remove-SmokeWorkspace -Path $workspace
}

Complete-Smoke -Name $name
