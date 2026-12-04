# A folder with more names than one filter frame carries (20,000): the app's IShellItemFilter is
# asked in batches and every item is reached. The DLL logs one "SetFilter ... hidden" line per
# batch; --hide-all makes each line's two numbers equal. Slow by nature (20,005 files).
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'many-files'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null
$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null
$dir = Join-Path $workspace 'many'
New-Item -ItemType Directory -Path $dir -Force | Out-Null
$count = 20005
for ($i = 0; $i -lt $count; $i++) {
    [System.IO.File]::WriteAllText((Join-Path $dir ('f{0:D5}.txt' -f $i)), '')
}
$probe = $null
$lastLog = ''
$pickerPid = 0
$skipReason = $null

try {
    Write-Host "--- $count files: the filter is asked in batches ---"
    $probe = Start-ProbePicker -Arguments @('--plain', '--hide-all', "--folder=$dir") -Tag 'many-files'
    $lastLog = $probe.LogPath
    if (-not $probe.Found) {
        Add-SmokeFailure 'the picker window did not appear'
    } else {
        $pickerPid = $probe.Picker.Id
        $ready = Wait-Until -TimeoutSeconds 90 -Condition {
            $asked = @((Get-DialogLog -ProcessId $probe.Probe.Id) -split "`r?`n" | Where-Object { $_ -match 'SetFilter .*hidden' })
            $asked.Count -ge 2 -and ($asked -join "`n").Contains(' of 5 hidden')
        }
        $asked = @((Get-DialogLog -ProcessId $probe.Probe.Id) -split "`r?`n" | Where-Object { $_ -match 'SetFilter .*hidden' })
        [void](Assert-True -Condition $ready -Label 'the second batch was asked' -Detail (($asked | Select-Object -Last 4) -join ' / '))
        $joined = $asked -join "`n"
        [void](Assert-True -Condition $joined.Contains('20000 of 20000 hidden') -Label 'the first batch holds 20,000 names' -Detail $joined)
        [void](Assert-True -Condition $joined.Contains('5 of 5 hidden') -Label 'the rest follows in a second batch' -Detail $joined)
        Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x1B   # Escape: cancel
        [void](Wait-Until -TimeoutSeconds 15 -Condition { $probe.Probe.HasExited })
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

if ($skipReason) { Skip-Smoke -Name $name -Reason $skipReason }
Complete-Smoke -Name $name
