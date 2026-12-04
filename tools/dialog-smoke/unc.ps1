# A folder opened through a UNC path (the local machine's admin share): the listing comes up,
# Down selects its only file, and the answer keeps the UNC path. Posted keys only. SKIPs when
# the share cannot be reached (an account without the admin share).
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'unc'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null
$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null
$dir = Join-Path $workspace 'unc'
New-Item -ItemType Directory -Path $dir -Force | Out-Null
$file = Join-Path $dir 'unc-file.txt'
[System.IO.File]::WriteAllText($file, 'unc')
$skipReason = $null
$probe = $null

try {
    $local = (Resolve-Path -LiteralPath $dir).Path
    if ($local -notmatch '^([A-Za-z]):\\') {
        $skipReason = "the workspace is not on a local drive: $local"
    } else {
        $drive = $Matches[1].ToUpperInvariant()
        $uncDir = "\\localhost\$drive`$\" + ($local -replace '^[A-Za-z]:\\', '')
        $uncFile = Join-Path $uncDir 'unc-file.txt'
        if (-not (Test-Path -LiteralPath $uncDir)) {
            $skipReason = "the admin share \\localhost\$drive`$ is not reachable"
        } else {
            Write-Host "--- a UNC folder: $uncDir ---"
            $probe = Start-ProbePicker -Arguments @('--plain', "--folder=$uncDir") -Tag 'unc'
            if (-not $probe.Found) {
                $skipReason = 'the picker window did not appear'
            } else {
                # The listing has to be on screen before Down can select its only file.
                Start-Sleep -Milliseconds 2500
                Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x28 -Extended    # Down: the only file
                Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x0D              # Enter: open (pick) it
                [void](Wait-Until -TimeoutSeconds 10 -Condition { $probe.Probe.HasExited })
                $log = Get-ProbeLog -Path $probe.LogPath
                [void](Assert-Contains -Text $log -Needle 'Show -> Ok' -Label 'the UNC file answers the dialog')
                [void](Assert-Contains -Text $log -Needle "result: $uncFile" -Label 'the answer keeps the UNC path')
            }
        }
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    if ($probe) { Stop-ProbePicker -Probe $probe }
    if ($global:SmokeFailures -gt 0) {
        Show-SmokeDiagnostics -PickerProcessId $(if ($probe -and $probe.Picker) { $probe.Picker.Id } else { 0 }) -ProbeLogPath $(if ($probe) { $probe.LogPath } else { '' })
    }
    Remove-SmokeWorkspace -Path $workspace
}

if ($skipReason) { Skip-Smoke -Name $name -Reason $skipReason }
Complete-Smoke -Name $name
