# Shortcuts in an Open dialog: a `.lnk` to a file is answered as its target; one to a folder is
# walked into (the dialog stays); FOS_NODEREFERENCELINKS answers the link file itself.
# Posted keys only.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'shortcut'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null
$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null
$dir = Join-Path $workspace 'links'
New-Item -ItemType Directory -Path $dir -Force | Out-Null
$target = Join-Path $dir 'target.txt'
$targetDir = Join-Path $dir 'targetdir'
[System.IO.File]::WriteAllText($target, 'target')
New-Item -ItemType Directory -Path $targetDir -Force | Out-Null
$fileLink = Join-Path $dir 'shortcut.lnk'
$dirLink = Join-Path $dir 'dirlink.lnk'
$skipReason = $null
$probe = $null
$lastLog = ''
$pickerPid = 0

try {
    # The links are made by the shell, the same way Explorer makes them.
    try {
        $shell = New-Object -ComObject WScript.Shell
        $s = $shell.CreateShortcut($fileLink); $s.TargetPath = $target; $s.Save()
        $s = $shell.CreateShortcut($dirLink); $s.TargetPath = $targetDir; $s.Save()
    } catch {
        $skipReason = "WScript.Shell could not make a shortcut: $($_.Exception.Message)"
    }

    if (-not $skipReason) {
        # --- a link to a file: the answer is the target ---
        Write-Host '--- .lnk to a file: answered as its target ---'
        $probe = Start-ProbePicker -Arguments @('--plain', "--name=$fileLink", "--folder=$dir") -Tag 'shortcut-file'
        $lastLog = $probe.LogPath
        if (-not $probe.Found) {
            Add-SmokeFailure 'no picker for the file-shortcut case'
        } else {
            $pickerPid = $probe.Picker.Id
            Start-Sleep -Milliseconds 1200
            Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x09   # list -> name box
            Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x0D   # Enter: Open
            [void](Wait-Until -TimeoutSeconds 10 -Condition { $probe.Probe.HasExited })
            $text = Get-ProbeLog -Path $probe.LogPath
            [void](Assert-Contains -Text $text -Needle 'Show -> Ok' -Label 'the shortcut answers the dialog')
            [void](Assert-Contains -Text $text -Needle "result: $target" -Label 'the answer is the link target')
            Stop-ProbePicker -Probe $probe
            $probe = $null
        }

        # --- a link to a folder: walked into, the dialog stays ---
        Write-Host '--- .lnk to a folder: walked into ---'
        $probe = Start-ProbePicker -Arguments @('--plain', "--name=$dirLink", "--folder=$dir") -Tag 'shortcut-dir'
        $lastLog = $probe.LogPath
        if (-not $probe.Found) {
            Add-SmokeFailure 'no picker for the folder-shortcut case'
        } else {
            $pickerPid = $probe.Picker.Id
            Start-Sleep -Milliseconds 1200
            Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x09   # list -> name box
            Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x0D   # Enter: walk into the target folder
            Start-Sleep -Milliseconds 1000
            $probe.Probe.Refresh()
            [void](Assert-True -Condition (-not $probe.Probe.HasExited) -Label 'a shortcut to a folder is not answered as a file')
            $text = Get-ProbeLog -Path $probe.LogPath
            [void](Assert-NotContains -Text $text -Needle 'Show -> Ok' -Label 'walking into the folder does not answer the app')
            Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x1B   # Escape: cancel
            [void](Wait-Until -TimeoutSeconds 10 -Condition { $probe.Probe.HasExited })
            Stop-ProbePicker -Probe $probe
            $probe = $null
        }

        # --- a folder link among several: Windows answers the files only ---
        Write-Host '--- a folder link in a multi answer is left out ---'
        $probe = Start-ProbePicker -Arguments @('--plain', '--multi', "--name=`"$dirLink`" `"$target`"", "--folder=$dir") -Tag 'shortcut-multi'
        $lastLog = $probe.LogPath
        if (-not $probe.Found) {
            Add-SmokeFailure 'no picker for the multi shortcut case'
        } else {
            $pickerPid = $probe.Picker.Id
            Start-Sleep -Milliseconds 1200
            Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x09   # list -> name box
            Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x0D   # Enter: Open
            [void](Wait-Until -TimeoutSeconds 10 -Condition { $probe.Probe.HasExited })
            $text = Get-ProbeLog -Path $probe.LogPath
            [void](Assert-Contains -Text $text -Needle 'Show -> Ok' -Label 'the files in a multi answer are returned')
            [void](Assert-Contains -Text $text -Needle "results: 1 [$target]" -Label 'the folder link is not among them')
            Stop-ProbePicker -Probe $probe
            $probe = $null
        }

        # --- FOS_NODEREFERENCELINKS: the link itself ---
        Write-Host '--- FOS_NODEREFERENCELINKS: the link file itself ---'
        $probe = Start-ProbePicker -Arguments @('--plain', '--no-deref-links', "--name=$fileLink", "--folder=$dir") -Tag 'shortcut-keep'
        $lastLog = $probe.LogPath
        if (-not $probe.Found) {
            Add-SmokeFailure 'no picker for the no-dereference case'
        } else {
            $pickerPid = $probe.Picker.Id
            Start-Sleep -Milliseconds 1200
            Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x09   # list -> name box
            Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x0D   # Enter: Open
            [void](Wait-Until -TimeoutSeconds 10 -Condition { $probe.Probe.HasExited })
            $text = Get-ProbeLog -Path $probe.LogPath
            [void](Assert-Contains -Text $text -Needle 'Show -> Ok' -Label 'the link is answered')
            [void](Assert-Contains -Text $text -Needle "result: $fileLink" -Label 'FOS_NODEREFERENCELINKS keeps the .lnk path')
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
