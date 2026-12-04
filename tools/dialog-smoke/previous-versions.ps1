# The split Open button's "Show previous versions" item: choosing it moves the dialog itself
# to the shell's Previous Versions results folder (Windows' `OnFolderChanging` / `OnFolderChange`,
# address bar "以前的 <name>"), and does not answer the dialog. Keyboard only: Down in the list
# selects the file, Tab twice reaches the split button, Down opens its list, Down twice moves
# from the app's two items to the system item, Enter runs it. The probe logs the folder's parsing
# name in `--probe-folder`, so the check does not depend on the display language.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'previous-versions'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null

$workspace = New-SmokeWorkspace -Name $name
$dir = Join-Path $workspace 'files'
New-Item -ItemType Directory -Path $dir -Force | Out-Null
Set-Content -LiteralPath (Join-Path $dir 'sample.txt') -Value 'x' -NoNewline
New-Item -ItemType Directory -Path (Join-Path $dir 'older') -Force | Out-Null
# A junction is a reparse point too; Windows still offers previous versions for it (measured
# with --native). Keep its own folder so it is the only item to select.
$jdir = Join-Path $workspace 'junction-view'
$jtarget = Join-Path $workspace 'junction-target'
New-Item -ItemType Directory -Path $jdir, $jtarget -Force | Out-Null
Set-Content -LiteralPath (Join-Path $jtarget 'inside.txt') -Value 'x' -NoNewline
New-Item -ItemType Junction -Path (Join-Path $jdir 'link') -Target $jtarget | Out-Null
New-IsolatedConfig -Workspace $workspace | Out-Null

$probe = $null
try {
    $probe = Start-ProbePicker -Arguments @('--only=drop', '--probe-folder', '--name=sample.txt', "--folder=$dir") -Tag 'previous-versions'
    if (-not $probe.Found) {
        Skip-Smoke -Name $name -Reason 'the picker window did not appear'
    }

    [void](Set-PickerForeground -Hwnd $probe.Hwnd -TimeoutSeconds 3 -ClickInert)
    Start-Sleep -Milliseconds 1500
    $h = $probe.Hwnd

    Invoke-PickerKey -Hwnd $h -Vk 0x28        # Down: select sample.txt in the list
    Start-Sleep -Milliseconds 300
    Invoke-PickerKey -Hwnd $h -Vk 0x09        # list -> name box
    Invoke-PickerKey -Hwnd $h -Vk 0x09        # name -> the split Open button
    Invoke-PickerKey -Hwnd $h -Vk 0x28        # Down: open the app's list

    $popup = Wait-SecondaryWindow -Primary $h -ProcessId $probe.Picker.Id -TimeoutSeconds 8
    if ($popup -eq [IntPtr]::Zero) {
        Add-SmokeFailure 'the split Open button did not open its list from Down'
    } else {
        Start-Sleep -Milliseconds 400
        Invoke-PickerKey -Hwnd $popup -Vk 0x28    # Down: Drop B (the list starts on Drop A)
        Invoke-PickerKey -Hwnd $popup -Vk 0x28    # Down: Show previous versions
        Invoke-PickerKey -Hwnd $popup -Vk 0x0D    # Enter: navigate, do not answer
        [void](Wait-Until -TimeoutSeconds 3 -Condition { -not [RfSmoke]::IsWindow($popup) })
    }

    # The shell folder arrives on the main window's event round; wait for its parsing name.
    $reached = Wait-Until -TimeoutSeconds 10 -Condition {
        (Get-ProbeLog -Path $probe.LogPath) -match 'parsing=Some\("::\{A3C3D402-E56C-4033-95F7-4885E80B0111\}'
    }
    $text = Get-ProbeLog -Path $probe.LogPath
    [void](Assert-True -Condition $reached -Label 'the dialog navigated to the Previous Versions results folder')
    [void](Assert-Contains -Text $text -Needle 'event OnControlActivating id=16' -Label 'opening the split list tells the app')
    [void](Assert-True -Condition (-not $probe.Probe.HasExited) -Label 'Show previous versions leaves the dialog open')
    [void](Assert-NotContains -Text $text -Needle 'Show -> ' -Label 'Show previous versions does not answer the dialog')
    [void](Assert-NotContains -Text $text -Needle 'event OnItemSelected id=16' -Label 'the split button reports no OnItemSelected')

    # Back returns to the folder the command was run from: the results folder is part of the
    # dialog's history like any other shell folder.
    $beforeBack = ([regex]::Matches($text, 'event OnFolderChange')).Count
    Invoke-AltKey -Hwnd $h -Vk 0x25                       # Alt+Left: Back
    $back = Wait-Until -TimeoutSeconds 10 -Condition {
        $now = Get-ProbeLog -Path $probe.LogPath
        ([regex]::Matches($now, 'event OnFolderChange')).Count -gt $beforeBack
    }
    [void](Assert-True -Condition $back -Label 'Back leaves the Previous Versions results folder')
    $afterBack = Get-ProbeLog -Path $probe.LogPath
    [void](Assert-Match -Text $afterBack -Regex 'folder display=Some\("[^"]*"\) parsing=Some\("[^"]*"\) path=Some\(' -Label 'Back returns to the original folder (a file-system path)')

    Stop-ProbePicker -Probe $probe
    $probe = $null

    # Native's system command still reaches the Previous Versions results folder under a
    # navigation root (`--native --nav-root` measured), so the picker's root check must not
    # refuse it. The app is still asked in OnFolderChanging.
    $probe = Start-ProbePicker -Arguments @('--only=drop', '--probe-folder', '--name=sample.txt', "--nav-root=$dir", "--folder=$dir") -Tag 'previous-versions-navroot'
    if (-not $probe.Found) {
        Add-SmokeFailure 'no picker for the navigation-root phase'
    } else {
        Start-Sleep -Milliseconds 1500
        $h = $probe.Hwnd
        Invoke-PickerKey -Hwnd $h -Vk 0x28
        Start-Sleep -Milliseconds 300
        Invoke-PickerKey -Hwnd $h -Vk 0x09
        Invoke-PickerKey -Hwnd $h -Vk 0x09
        Invoke-PickerKey -Hwnd $h -Vk 0x28
        $popup = Wait-SecondaryWindow -Primary $h -ProcessId $probe.Picker.Id -TimeoutSeconds 8
        if ($popup -eq [IntPtr]::Zero) {
            Add-SmokeFailure 'the split Open button did not open its list under a navigation root'
        } else {
            Start-Sleep -Milliseconds 400
            Invoke-PickerKey -Hwnd $popup -Vk 0x28
            Invoke-PickerKey -Hwnd $popup -Vk 0x28
            Invoke-PickerKey -Hwnd $popup -Vk 0x0D
            [void](Wait-Until -TimeoutSeconds 3 -Condition { -not [RfSmoke]::IsWindow($popup) })
        }
        $rootReached = Wait-Until -TimeoutSeconds 10 -Condition {
            (Get-ProbeLog -Path $probe.LogPath) -match 'parsing=Some\("::\{A3C3D402-E56C-4033-95F7-4885E80B0111\}'
        }
        [void](Assert-True -Condition $rootReached -Label 'Show previous versions is not refused by SetNavigationRoot')
        Stop-ProbePicker -Probe $probe
        $probe = $null
    }

    # A UNC path keeps its UNC form and is not local: native's query says IsLocal:000b=0
    # (measured over \\localhost\C$). The admin share is optional; skip this phase without it.
    $uncDir = '\\localhost\C$' + $dir.Substring(2)
    if (Test-Path -LiteralPath $uncDir) {
        $probe = Start-ProbePicker -Arguments @('--only=drop', '--probe-folder', '--name=sample.txt', "--folder=$uncDir") -Tag 'previous-versions-unc'
        if (-not $probe.Found) {
            Add-SmokeFailure 'no picker for the UNC phase'
        } else {
            Start-Sleep -Milliseconds 1500
            $h = $probe.Hwnd
            Invoke-PickerKey -Hwnd $h -Vk 0x28
            Start-Sleep -Milliseconds 300
            Invoke-PickerKey -Hwnd $h -Vk 0x09
            Invoke-PickerKey -Hwnd $h -Vk 0x09
            Invoke-PickerKey -Hwnd $h -Vk 0x28
            $popup = Wait-SecondaryWindow -Primary $h -ProcessId $probe.Picker.Id -TimeoutSeconds 8
            if ($popup -eq [IntPtr]::Zero) {
                Add-SmokeFailure 'the split Open button did not open its list over UNC'
            } else {
                Start-Sleep -Milliseconds 400
                Invoke-PickerKey -Hwnd $popup -Vk 0x28
                Invoke-PickerKey -Hwnd $popup -Vk 0x28
                Invoke-PickerKey -Hwnd $popup -Vk 0x0D
                [void](Wait-Until -TimeoutSeconds 3 -Condition { -not [RfSmoke]::IsWindow($popup) })
            }
            $uncReached = Wait-Until -TimeoutSeconds 10 -Condition {
                (Get-ProbeLog -Path $probe.LogPath) -match 'A3C3D402-E56C-4033-95F7-4885E80B0111.*IsLocal:000b=0&'
            }
            [void](Assert-True -Condition $uncReached -Label 'a UNC path navigates with IsLocal=0')
            [void](Assert-True -Condition (-not $probe.Probe.HasExited) -Label 'the UNC previous-versions dialog stays open')
            Stop-ProbePicker -Probe $probe
            $probe = $null
        }
    } else {
        Write-Host "note: $uncDir is not reachable; skipping the UNC previous-versions phase"
    }

    # A folder has previous versions too. Folders sort before files, so Down selects `older`
    # without depending on the file's name.
    $probe = Start-ProbePicker -Arguments @('--only=drop', '--probe-folder', "--folder=$dir") -Tag 'previous-versions-folder'
    if (-not $probe.Found) {
        Add-SmokeFailure 'no picker for the folder phase'
    } else {
        Start-Sleep -Milliseconds 1500
        $h = $probe.Hwnd
        Invoke-PickerKey -Hwnd $h -Vk 0x28
        Start-Sleep -Milliseconds 300
        Invoke-PickerKey -Hwnd $h -Vk 0x09
        Invoke-PickerKey -Hwnd $h -Vk 0x09
        Invoke-PickerKey -Hwnd $h -Vk 0x28
        $popup = Wait-SecondaryWindow -Primary $h -ProcessId $probe.Picker.Id -TimeoutSeconds 8
        if ($popup -eq [IntPtr]::Zero) {
            Add-SmokeFailure 'the split Open button did not open its list for a folder'
        } else {
            Start-Sleep -Milliseconds 400
            Invoke-PickerKey -Hwnd $popup -Vk 0x28
            Invoke-PickerKey -Hwnd $popup -Vk 0x28
            Invoke-PickerKey -Hwnd $popup -Vk 0x0D
            [void](Wait-Until -TimeoutSeconds 3 -Condition { -not [RfSmoke]::IsWindow($popup) })
        }
        $folderReached = Wait-Until -TimeoutSeconds 10 -Condition {
            (Get-ProbeLog -Path $probe.LogPath) -match 'A3C3D402-E56C-4033-95F7-4885E80B0111.*Name=older&'
        }
        $folderText = Get-ProbeLog -Path $probe.LogPath
        [void](Assert-True -Condition $folderReached -Label 'a folder navigates to its Previous Versions results')
        [void](Assert-True -Condition (-not $probe.Probe.HasExited) -Label 'the folder previous-versions dialog stays open')
        Stop-ProbePicker -Probe $probe
        $probe = $null
    }

    # A junction keeps FILE_ATTRIBUTE_REPARSE_POINT; Windows still offers the command (measured
    # with --native), so the picker must not hide it for the reparse bit alone. Its folder holds
    # only `link`, so Down selects it.
    $probe = Start-ProbePicker -Arguments @('--only=drop', '--probe-folder', "--folder=$jdir") -Tag 'previous-versions-junction'
    if (-not $probe.Found) {
        Add-SmokeFailure 'no picker for the junction phase'
    } else {
        Start-Sleep -Milliseconds 1500
        $h = $probe.Hwnd
        Invoke-PickerKey -Hwnd $h -Vk 0x28
        Start-Sleep -Milliseconds 300
        Invoke-PickerKey -Hwnd $h -Vk 0x09
        Invoke-PickerKey -Hwnd $h -Vk 0x09
        Invoke-PickerKey -Hwnd $h -Vk 0x28
        $popup = Wait-SecondaryWindow -Primary $h -ProcessId $probe.Picker.Id -TimeoutSeconds 8
        if ($popup -eq [IntPtr]::Zero) {
            Add-SmokeFailure 'the split Open button did not open its list for a junction'
        } else {
            Start-Sleep -Milliseconds 400
            Invoke-PickerKey -Hwnd $popup -Vk 0x28
            Invoke-PickerKey -Hwnd $popup -Vk 0x28
            Invoke-PickerKey -Hwnd $popup -Vk 0x0D
            [void](Wait-Until -TimeoutSeconds 3 -Condition { -not [RfSmoke]::IsWindow($popup) })
        }
        $junctionReached = Wait-Until -TimeoutSeconds 10 -Condition {
            (Get-ProbeLog -Path $probe.LogPath) -match 'A3C3D402-E56C-4033-95F7-4885E80B0111.*Name=link&'
        }
        $junctionText = Get-ProbeLog -Path $probe.LogPath
        [void](Assert-True -Condition $junctionReached -Label 'a junction gets the previous-versions command')
        [void](Assert-True -Condition (-not $probe.Probe.HasExited) -Label 'the junction previous-versions dialog stays open')
        [void](Assert-NotContains -Text $junctionText -Needle 'Show -> ' -Label 'the junction command does not answer the dialog')
        Stop-ProbePicker -Probe $probe
        $probe = $null
    }

    # The app may refuse the folder change. The command is an ordinary folder change for that:
    # the view stays where it was, and the dialog is still open.
    $probe = Start-ProbePicker -Arguments @(
        '--only=drop', '--probe-folder', '--name=sample.txt', "--folder=$dir", '--deny-nav-after=1'
    ) -Tag 'previous-versions-denied'
    if (-not $probe.Found) {
        Add-SmokeFailure 'no picker for the denied previous-versions phase'
    } else {
        Start-Sleep -Milliseconds 1500
        $h = $probe.Hwnd
        Invoke-PickerKey -Hwnd $h -Vk 0x28
        Start-Sleep -Milliseconds 300
        Invoke-PickerKey -Hwnd $h -Vk 0x09
        Invoke-PickerKey -Hwnd $h -Vk 0x09
        Invoke-PickerKey -Hwnd $h -Vk 0x28
        $popup = Wait-SecondaryWindow -Primary $h -ProcessId $probe.Picker.Id -TimeoutSeconds 8
        if ($popup -eq [IntPtr]::Zero) {
            Add-SmokeFailure 'the split Open button did not open its list for the denied change'
        } else {
            Start-Sleep -Milliseconds 400
            Invoke-PickerKey -Hwnd $popup -Vk 0x28
            Invoke-PickerKey -Hwnd $popup -Vk 0x28
            Invoke-PickerKey -Hwnd $popup -Vk 0x0D
            [void](Wait-Until -TimeoutSeconds 3 -Condition { -not [RfSmoke]::IsWindow($popup) })
        }
        Start-Sleep -Milliseconds 1000
        $denied = Get-ProbeLog -Path $probe.LogPath
        [void](Assert-NotContains -Text $denied -Needle 'parsing=Some("::{A3C3D402-' -Label 'a refused OnFolderChanging keeps the previous-versions command from moving')
        [void](Assert-True -Condition (-not $probe.Probe.HasExited) -Label 'the denied previous-versions dialog stays open')
        Stop-ProbePicker -Probe $probe
        $probe = $null
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    if ($probe) { Stop-ProbePicker -Probe $probe }
    Remove-SmokeWorkspace -Path $workspace
}

if ($global:SmokeFailures -gt 0) { Complete-Smoke -Name $name }
Complete-Smoke -Name $name
