# The dialog's start-folder pin on a phone: pressing it stores the storage's desktop-absolute
# parsing name (not a file-system path), and the next dialog for the same app opens there even
# when the app asks for another folder. SKIP when no portable device is connected or the
# picker cannot take the foreground/pointer.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'phone-pin'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null

$sh = New-Object -ComObject Shell.Application
$pc = $sh.NameSpace(17)
$phone = $pc.Items() | Where-Object { $_.IsFolder -and $_.Path -like '::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\\?\usb#*' } | Select-Object -First 1
if (-not $phone) {
    Skip-Smoke -Name $name -Reason 'no portable (MTP) device under This PC'
}
$storage = $phone.GetFolder.Items() | Where-Object { $_.IsFolder } | Select-Object -First 1
if (-not $storage) {
    Skip-Smoke -Name $name -Reason 'the portable device has no storage folder'
}
$storageParsing = $storage.Path
$chain = "$($phone.Name)|$($storage.Name)"

$workspace = New-SmokeWorkspace -Name $name
$config = New-IsolatedConfig -Workspace $workspace
$settings = Join-Path $config 'settings.toml'
$probe = $null
try {
    $probe = Start-ProbePicker -Arguments @("--folder-device=$chain") -Tag 'phone-pin'
    if (-not $probe.Found) {
        Skip-Smoke -Name $name -Reason 'the picker window did not appear'
    }
    Start-Sleep -Milliseconds 1500
    if (-not (Set-PickerForeground -Hwnd $probe.Hwnd -TimeoutSeconds 5 -ClickInert)) {
        Skip-Smoke -Name $name -Reason 'the picker did not take the foreground'
    }
    # The pin button is the first button of the strip's left group (logical client 91, 653 on
    # the default 1100 x 700 window, measured at 150 %).
    Invoke-PickerClick -Hwnd $probe.Hwnd -X 91 -Y 653 -SettleMs 1000
    $pinned = Wait-Until -TimeoutSeconds 5 -Condition {
        (Test-Path -LiteralPath $settings) -and
        (Get-Content -LiteralPath $settings -Raw) -match '(?s)\[dialog_folders\].*SID-\{'
    }
    [void](Assert-True -Condition $pinned -Label 'the pin writes the phone storage under dialog_folders')
    $saved = Get-Content -LiteralPath $settings -Raw
    [void](Assert-Contains -Text $saved -Needle $storageParsing -Label 'the stored start folder is the storage parsing name')
    Stop-ProbePicker -Probe $probe
    $probe = $null

    # A new dialog for the same app asks for C:\Windows; the pin must win and show the storage.
    $probe = Start-ProbePicker -Arguments @('--probe-folder', '--folder=C:\Windows') -Tag 'phone-pin-reopen'
    if (-not $probe.Found) {
        Add-SmokeFailure 'no picker for the pinned reopen phase'
    } else {
        $reached = Wait-Until -TimeoutSeconds 15 -Condition {
            (Get-ProbeLog -Path $probe.LogPath) -match 'parsing=Some\("::\{20D04FE0-.*SID-\{'
        }
        $text = Get-ProbeLog -Path $probe.LogPath
        [void](Assert-True -Condition $reached -Label 'a pinned phone storage is where the next dialog opens')
        [void](Assert-Contains -Text $text -Needle 'path=None' -Label 'the pinned folder is a shell item, not a file-system path')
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
