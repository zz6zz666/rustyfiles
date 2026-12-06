# Posted keyboard, no pointer: Tab / Shift+Tab order, Space on a push button and a check box,
# arrows in the radio list, Space opening a menu, Down opening the split Open button's list,
# Tab into an edit box, and Escape from the strip. Keys are posted with their scan codes, so the
# picker does not have to be the foreground window; only a picker window is required.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'keyboard'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null
$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null

$probe = $null
$pickerPid = 0
$lastKeyboardLog = ''
$skipReason = $null

try {
    # --- Tab through the full control set; Space / arrows on each control ---------------------
    $probe = Start-ProbePicker -Arguments @() -Tag 'keyboard'
    $lastKeyboardLog = $probe.LogPath
    if (-not $probe.Found) {
        $skipReason = 'the picker window did not appear'
    } else {
        $pickerPid = $probe.Picker.Id
        [void](Set-PickerForeground -Hwnd $probe.Hwnd -TimeoutSeconds 3 -ClickInert)
        # The picker has to finish its first frame before posted keys land in its key map.
        Start-Sleep -Milliseconds 1500
        $h = $probe.Hwnd

        Invoke-PickerKey -Hwnd $h -Vk 0x09        # list -> name box
        Invoke-PickerKey -Hwnd $h -Vk 0x09        # name -> Button 10
        Invoke-PickerKey -Hwnd $h -Vk 0x20        # Space: OnButtonClicked 10 (hides the combo)
        Invoke-PickerKey -Hwnd $h -Vk 0x09        # -> Check 11
        Invoke-PickerKey -Hwnd $h -Vk 0x20        # Space: OnCheckButtonToggled 11 (turned off)
        Invoke-PickerKey -Hwnd $h -Vk 0x09        # (combo 12 hidden) -> Radio 13
        Invoke-PickerKey -Hwnd $h -Vk 0x27        # Right: item 1 (wrapped)
        Invoke-PickerKey -Hwnd $h -Vk 0x27        # Right: item 2
        Invoke-PickerKey -Hwnd $h -Vk 0x09        # -> Edit 14 (its field takes the keyboard)
        Invoke-PickerKey -Hwnd $h -Vk 0x09        # -> Menu 15
        Invoke-PickerKey -Hwnd $h -Vk 0x20        # Space: the menu opens its popup (OnControlActivating 15)
        $popup = Wait-SecondaryWindow -Primary $h -ProcessId $pickerPid -TimeoutSeconds 5
        if ($popup -eq [IntPtr]::Zero) {
            Add-SmokeFailure 'the menu did not open a popup from Space'
        } else {
            Start-Sleep -Milliseconds 400
            Invoke-PickerKey -Hwnd $popup -Vk 0x28    # Down: item 2
            Invoke-PickerKey -Hwnd $popup -Vk 0x0D    # Enter: OnItemSelected 15 item 2
            [void](Wait-Until -TimeoutSeconds 3 -Condition { -not [RfSmoke]::IsWindow($popup) })
        }
        # (the open drop-down is the split Open button: one Tab stop, and Space / Enter there
        # opens the dialog; Down opens its list, tested in its own phase below)
        Invoke-PickerKey -Hwnd $h -Vk 0x09        # -> Open (split, keyed as Open)
        Invoke-PickerKey -Hwnd $h -Vk 0x09        # -> Cancel
        Invoke-PickerKey -Hwnd $h -Vk 0x20        # Space: Cancel closes the dialog

        [void](Wait-Until -TimeoutSeconds 10 -Condition { $probe.Probe.HasExited })
        $text = Get-ProbeLog -Path $probe.LogPath

        foreach ($want in @(
            'event OnButtonClicked id=10',
            'event OnCheckButtonToggled id=11 checked=false',
            'event OnItemSelected id=13 item=1',
            'event OnItemSelected id=13 item=2',
            'event OnControlActivating id=14',
            'event OnControlActivating id=15',
            'event OnItemSelected id=15 item=2',
            'Show -> Error { code: HRESULT(0x800704C7)'
        )) {
            [void](Assert-Contains -Text $text -Needle $want)
        }
        [void](Assert-True -Condition $probe.Probe.HasExited -Label 'the dialog answered when Cancel was pressed')

        Stop-ProbePicker -Probe $probe
        $probe = $null
    }

    # --- A combo box opens its list from the keyboard too -----------------------------------
    if (-not $skipReason) {
        $probe = Start-ProbePicker -Arguments @() -Tag 'keyboard-combo'
        $lastKeyboardLog = $probe.LogPath
        if (-not $probe.Found) {
            Add-SmokeFailure 'no picker for the combo phase'
        } else {
            $pickerPid = $probe.Picker.Id
            Start-Sleep -Milliseconds 1200
            $h = $probe.Hwnd
            Invoke-PickerKey -Hwnd $h -Vk 0x09    # list -> name box
            Invoke-PickerKey -Hwnd $h -Vk 0x09    # -> Button 10
            Invoke-PickerKey -Hwnd $h -Vk 0x09    # -> Check 11
            Invoke-PickerKey -Hwnd $h -Vk 0x09    # -> Combo 12
            Invoke-PickerKey -Hwnd $h -Vk 0x20    # Space: the combo opens its list
            $popup = Wait-SecondaryWindow -Primary $h -ProcessId $pickerPid -TimeoutSeconds 5
            if ($popup -eq [IntPtr]::Zero) {
                Add-SmokeFailure 'the combo did not open a popup from Space'
            } else {
                Start-Sleep -Milliseconds 400
                Invoke-PickerKey -Hwnd $popup -Vk 0x28    # Down: item 2
                Invoke-PickerKey -Hwnd $popup -Vk 0x0D    # Enter: OnItemSelected 12 item 2
                [void](Wait-Until -TimeoutSeconds 3 -Condition { -not [RfSmoke]::IsWindow($popup) })
            }
            Invoke-PickerKey -Hwnd $h -Vk 0x1B            # Escape: cancel
            [void](Wait-Until -TimeoutSeconds 10 -Condition { $probe.Probe.HasExited })
            $comboText = Get-ProbeLog -Path $probe.LogPath
            [void](Assert-Contains -Text $comboText -Needle 'event OnItemSelected id=12 item=2' -Label 'the combo list answered from the keyboard')
            Stop-ProbePicker -Probe $probe
            $probe = $null
        }
    }

    # --- EnableOpenDropDown: the split Open button, Down opens its list ------------------------
    if (-not $skipReason) {
        $dropDir = Join-Path $workspace 'drop'
        New-Item -ItemType Directory -Path $dropDir -Force | Out-Null
        Set-Content -LiteralPath (Join-Path $dropDir 'sample.txt') -Value 'x' -NoNewline
        $probe = Start-ProbePicker -Arguments @('--only=drop', '--name=sample.txt', "--folder=$dropDir") -Tag 'keyboard-drop'
        $lastKeyboardLog = $probe.LogPath
        if (-not $probe.Found) {
            Add-SmokeFailure 'no picker for the drop-down phase'
        } else {
            $pickerPid = $probe.Picker.Id
            [void](Set-PickerForeground -Hwnd $probe.Hwnd -TimeoutSeconds 3 -ClickInert)
            Start-Sleep -Milliseconds 1500
            $h = $probe.Hwnd
            Invoke-PickerKey -Hwnd $h -Vk 0x09        # list -> name box
            Invoke-PickerKey -Hwnd $h -Vk 0x09        # name -> the split Open button
            Invoke-PickerKey -Hwnd $h -Vk 0x28        # Down: opens the app's list
            $popup = Wait-SecondaryWindow -Primary $h -ProcessId $pickerPid -TimeoutSeconds 8
            if ($popup -eq [IntPtr]::Zero) {
                Add-SmokeFailure 'the split Open button did not open its list from Down'
            } else {
                Start-Sleep -Milliseconds 400
                Invoke-PickerKey -Hwnd $popup -Vk 0x28    # Down: item 2 (the list starts on item 1)
                Invoke-PickerKey -Hwnd $popup -Vk 0x0D    # Enter: choose it and open
                [void](Wait-Until -TimeoutSeconds 10 -Condition { $probe.Probe.HasExited })
            }
            $text = Get-ProbeLog -Path $probe.LogPath
            [void](Assert-Contains -Text $text -Needle 'event OnControlActivating id=16' -Label 'opening the split list tells the app')
            [void](Assert-Contains -Text $text -Needle 'Show -> Ok' -Label 'the chosen item opens the dialog')
            [void](Assert-Contains -Text $text -Needle 'drop=2' -Label 'the chosen item is what GetSelectedControlItem reads')
            [void](Assert-NotContains -Text $text -Needle 'event OnItemSelected id=16' -Label 'the split Open button reports no OnItemSelected')
            Stop-ProbePicker -Probe $probe
            $probe = $null
        }
    }

    # --- Escape from the strip cancels, as Windows' own dialog does ---------------------------
    if (-not $skipReason) {
        $probe = Start-ProbePicker -Arguments @() -Tag 'keyboard-escape'
        $lastKeyboardLog = $probe.LogPath
        if (-not $probe.Found) {
            Add-SmokeFailure 'no picker for the Escape phase'
        } else {
            $pickerPid = $probe.Picker.Id
            Start-Sleep -Milliseconds 1200
            $h = $probe.Hwnd
            Invoke-PickerKey -Hwnd $h -Vk 0x09    # list -> name box
            Invoke-PickerKey -Hwnd $h -Vk 0x09    # name -> the app's first control
            Invoke-PickerKey -Hwnd $h -Vk 0x1B    # Escape: cancel

            [void](Wait-Until -TimeoutSeconds 10 -Condition { $probe.Probe.HasExited })
            $escapeText = Get-ProbeLog -Path $probe.LogPath
            [void](Assert-Contains -Text $escapeText -Needle 'Show -> Error { code: HRESULT(0x800704C7)' -Label 'Escape from the strip cancels')
            Stop-ProbePicker -Probe $probe
            $probe = $null
        }
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    if ($probe) { Stop-ProbePicker -Probe $probe }
    if ($global:SmokeFailures -gt 0) { Show-SmokeDiagnostics -PickerProcessId $pickerPid -ProbeLogPath $lastKeyboardLog }
    Remove-SmokeWorkspace -Path $workspace
}

if ($skipReason) { Skip-Smoke -Name $name -Reason $skipReason }
Complete-Smoke -Name $name
