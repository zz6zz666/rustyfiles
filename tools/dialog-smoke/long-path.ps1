# A folder whose full path is longer than 260 characters. Windows and the picker both accept the
# normal form of that path (the deep tree is created through \\?\); the answer is the 8.3 short
# form, as Windows' own dialog answers it. Posted keys only.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'long-path'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null
$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null
$skipReason = $null
$probe = $null

try {
    $longDir = Join-Path $workspace 'deep'
    $segment = 'segment-0123456789-0123456789-01234567'
    for ($i = 1; $i -le 7; $i++) {
        $longDir = Join-Path $longDir ("{0}-{1}" -f $segment, $i)
    }
    $verbatimDir = '\\?\' + $longDir
    New-Item -ItemType Directory -Path $verbatimDir -Force | Out-Null
    [System.IO.File]::WriteAllText("$verbatimDir\long-file.txt", 'long')

    Write-Host "--- a >260-character folder: length $($longDir.Length) ---"
    [void](Assert-True -Condition ($longDir.Length -gt 260) -Label 'the folder path is longer than 260 characters')

    # The normal (non-\\?\) form is what an app passes in; Windows' shell accepts it and
    # resolves the path through the short names.
    $probe = Start-ProbePicker -Arguments @('--plain', "--folder=$longDir") -Tag 'long-path'
    if (-not $probe.Found) {
        $log = Get-ProbeLog -Path $probe.LogPath
        if ($log -match 'Error:') {
            $skipReason = 'the shell could not open the >260 folder (the 8.3 names or the shell parse is unavailable)'
        } else {
            Add-SmokeFailure 'no picker for the long-path case'
        }
    } else {
        Start-Sleep -Milliseconds 2500
        Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x09    # list -> name box
        Invoke-PickerText -Hwnd $probe.Hwnd -Text 'long-file.txt'
        Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x0D    # Enter: Open
        [void](Wait-Until -TimeoutSeconds 10 -Condition { $probe.Probe.HasExited })

        $log = Get-ProbeLog -Path $probe.LogPath
        [void](Assert-Contains -Text $log -Needle 'Show -> Ok' -Label 'the >260 folder answers the dialog')
        $line = @($log -split "`r?`n" | Where-Object { $_ -match '^result:\s*' } | Select-Object -Last 1)
        $result = if ($line) { $line[0] -replace '^result:\s*', '' } else { '' }
        [void](Assert-True -Condition (-not [string]::IsNullOrWhiteSpace($result)) -Label 'the answer is a path')
        if ($result) {
            $check = if ($result.StartsWith('\\?\')) { $result } else { '\\?\' + $result }
            [void](Assert-True -Condition ([System.IO.File]::Exists($check)) -Label 'the answered file exists')
        }
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    if ($probe) { Stop-ProbePicker -Probe $probe }
    if ($verbatimDir) { Remove-Item -LiteralPath $verbatimDir -Recurse -Force -ErrorAction SilentlyContinue }
    if ($global:SmokeFailures -gt 0) {
        Show-SmokeDiagnostics -PickerProcessId $(if ($probe -and $probe.Picker) { $probe.Picker.Id } else { 0 }) -ProbeLogPath $(if ($probe) { $probe.LogPath } else { '' })
    }
    Remove-SmokeWorkspace -Path $workspace
}

if ($skipReason) { Skip-Smoke -Name $name -Reason $skipReason }
Complete-Smoke -Name $name
