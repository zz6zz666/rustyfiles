# The app changes its dialog's title, name and default extension while the picker is open.
# The title reaches the window, the name box follows, and Save answers with the default
# extension applied. Posted keys only; no pointer.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'runtime-updates'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null
$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null
$probe = $null

try {
    $probe = Start-ProbePicker -Arguments @(
        '--save', '--only=push', '--change-dialog', '--runtime-file-types', '--name=before.txt', "--folder=$workspace"
    ) -Tag 'runtime-updates'
    if (-not $probe.Found) {
        Add-SmokeFailure 'no picker for the runtime-update case'
    } else {
        Start-Sleep -Milliseconds 1500
        $h = $probe.Hwnd
        # With one control the name box has the focus; Tab reaches the app's push button.
        Invoke-PickerKey -Hwnd $h -Vk 0x09
        Invoke-PickerKey -Hwnd $h -Vk 0x20
        Start-Sleep -Milliseconds 900

        $title = New-Object System.Text.StringBuilder 512
        [void][RfSmoke]::GetWindowTextW($h, $title, $title.Capacity)
        [void](Assert-Contains -Text $title.ToString() -Needle 'Title changed by app' -Label 'SetTitle reaches the picker window')
        $pickerLog = Get-DialogLog -ProcessId $probe.Picker.Id
        [void](Assert-Contains -Text $pickerLog -Needle 'app picker:' -Label 'the picker is still running')
        [void](Assert-Contains -Text $pickerLog -Needle 'app picker: ok label "Changed"' -Label 'SetOkButtonLabel reaches the picker button')
        [void](Assert-Contains -Text $pickerLog -Needle 'app picker: filter index 2' -Label 'SetFileTypeIndex reaches the picker listing')

        # The push button has the focus; with the file type box present two Tabs reach Open,
        # Enter saves the name the app set (with the default extension the app set).
        Invoke-PickerKey -Hwnd $h -Vk 0x09
        Invoke-PickerKey -Hwnd $h -Vk 0x09
        Invoke-PickerKey -Hwnd $h -Vk 0x0D
        [void](Wait-Until -TimeoutSeconds 8 -Condition { $probe.Probe.HasExited })
        $text = Get-ProbeLog -Path $probe.LogPath
        [void](Assert-Contains -Text $text -Needle 'runtime-name.txt' -Label 'SetFileName and SetDefaultExtension reach Save')
        [void](Assert-Contains -Text $text -Needle 'Show -> Ok' -Label 'the changed name answers the dialog')

        Stop-ProbePicker -Probe $probe
        $probe = $null

        # The app's Close while the picker is open: the picker closes and Show answers the
        # HRESULT the app gave Close.
        $probe = Start-ProbePicker -Arguments @(
            '--save', '--only=push', '--close-on-button', '--name=before.txt', "--folder=$workspace"
        ) -Tag 'runtime-close'
        if (-not $probe.Found) {
            Add-SmokeFailure 'no picker for the Close case'
        } else {
            Start-Sleep -Milliseconds 1500
            $h = $probe.Hwnd
            Invoke-PickerKey -Hwnd $h -Vk 0x09
            Invoke-PickerKey -Hwnd $h -Vk 0x20
            [void](Wait-Until -TimeoutSeconds 8 -Condition { $probe.Probe.HasExited })
            $closeText = Get-ProbeLog -Path $probe.LogPath
            [void](Assert-Contains -Text $closeText -Needle 'event OnButtonClicked id=10' -Label 'the button reached the app')
            [void](Assert-Contains -Text $closeText -Needle 'HRESULT(0x800704C7)' -Label 'Close ends Show with ERROR_CANCELLED')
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

Complete-Smoke -Name $name
