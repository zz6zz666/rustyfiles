# A wildcard typed into an Open dialog's name box filters the list (Windows' dialog does the
# same and stays open). The file the list is left with is picked, proving what the filter left.
# Posted keys, then a click on the first row.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'wildcard'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null

if (-not (Test-DesktopAvailable)) {
    Skip-Smoke -Name $name -Reason 'no interactive desktop (the filtered row is picked with a pointer click)'
}

$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null
$dir = Join-Path $workspace 'files'
New-Item -ItemType Directory -Path $dir -Force | Out-Null
[System.IO.File]::WriteAllText((Join-Path $dir 'alpha.txt'), 'a')
[System.IO.File]::WriteAllText((Join-Path $dir 'beta.txt'), 'b')
[System.IO.File]::WriteAllText((Join-Path $dir 'note.md'), 'm')
$expected = Join-Path $dir 'note.md'
$nav = Join-Path $workspace 'nav'
$navSub = Join-Path $nav 'sub'
New-Item -ItemType Directory -Path $navSub -Force | Out-Null
[System.IO.File]::WriteAllText((Join-Path $navSub 'aaa.txt'), 'a')
[System.IO.File]::WriteAllText((Join-Path $navSub 'zzz.md'), 'z')
$navExpected = Join-Path $navSub 'zzz.md'
$probe = $null
$lastLog = ''
$pickerPid = 0

try {
    $probe = Start-ProbePicker -Arguments @('--plain', "--folder=$dir") -Tag 'wildcard'
    $lastLog = $probe.LogPath
    if (-not $probe.Found) {
        Add-SmokeFailure 'the picker window did not appear'
    } else {
        $pickerPid = $probe.Picker.Id
        Start-Sleep -Milliseconds 1200
        Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x09          # list -> name box
        Invoke-PickerText -Hwnd $probe.Hwnd -Text '*.md'      # the wildcard
        Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x0D           # Enter: filter the list
        Start-Sleep -Milliseconds 800
        $probe.Probe.Refresh()
        [void](Assert-True -Condition (-not $probe.Probe.HasExited) -Label 'a wildcard keeps the dialog open')

        # The first row now is the only .md file; picking it answers that file.
        # (the first row of the list: ~170 logical px below the client's top)
        Invoke-PickerClick -Hwnd $probe.Hwnd -X 389 -Y 170 -SettleMs 600
        Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x0D           # Enter: pick the row
        [void](Wait-Until -TimeoutSeconds 10 -Condition { $probe.Probe.HasExited })
        $text = Get-ProbeLog -Path $probe.LogPath
        [void](Assert-Contains -Text $text -Needle 'Show -> Ok' -Label 'the filtered list answers')
        [void](Assert-Contains -Text $text -Needle "result: $expected" -Label 'the wildcard left only the matching file')
        Stop-ProbePicker -Probe $probe
        $probe = $null
    }

    # --- the wildcard stays while the box keeps its text (Windows' dialog does) --------------
    if ($global:SmokeFailures -eq 0) {
        Write-Host '--- the wildcard stays across navigation ---'
        $probe = Start-ProbePicker -Arguments @('--plain', "--folder=$nav") -Tag 'wildcard-nav'
        $lastLog = $probe.LogPath
        if (-not $probe.Found) {
            Add-SmokeFailure 'no picker for the wildcard navigation case'
        } else {
            $pickerPid = $probe.Picker.Id
            Start-Sleep -Milliseconds 1200
            Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x09          # list -> name box
            Invoke-PickerText -Hwnd $probe.Hwnd -Text '*.md'
            Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x0D           # Enter: filter
            Start-Sleep -Milliseconds 700
            # the first row is the subfolder: click and Enter walk into it
            Invoke-PickerClick -Hwnd $probe.Hwnd -X 389 -Y 170 -SettleMs 500
            Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x0D
            Start-Sleep -Milliseconds 1000
            # inside, only zzz.md matches: it is the first row (aaa.txt would be without the filter)
            Invoke-PickerClick -Hwnd $probe.Hwnd -X 389 -Y 170 -SettleMs 500
            Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x0D
            [void](Wait-Until -TimeoutSeconds 10 -Condition { $probe.Probe.HasExited })
            $text = Get-ProbeLog -Path $probe.LogPath
            [void](Assert-Contains -Text $text -Needle 'Show -> Ok' -Label 'the filtered subfolder answers')
            [void](Assert-Contains -Text $text -Needle "result: $navExpected" -Label 'the wildcard still filters after navigation')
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

Complete-Smoke -Name $name
