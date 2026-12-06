# SetFilter edges: (1) SetFilter while the dialog is open filters the listing on screen at
# once; (2) a file the watcher adds later is put to the filter too. Pressing the probe's Button
# 10 calls SetFilter (--filter-on-button). Posted keys only.
#
# The "N of M hidden" lines are written by the app's DLL in control_probe, so they are filtered
# by the PROBE pid, not the picker's.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'filter'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null
$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null

$dir = Join-Path $workspace 'listing'
New-Item -ItemType Directory -Path $dir -Force | Out-Null
Set-Content -LiteralPath (Join-Path $dir 'a.txt') -Value 'a'
Set-Content -LiteralPath (Join-Path $dir 'b.txt') -Value 'b'

$probe = $null
$pickerPid = 0
$skipReason = $null

try {
    $probe = Start-ProbePicker -Arguments @("--folder=$dir", '--filter-on-button') -Tag 'filter'
    if (-not $probe.Found) {
        $skipReason = 'the picker window did not appear'
    } else {
        $pickerPid = $probe.Picker.Id
        $probePid = $probe.Probe.Id
        # The first folder listing must be on screen before the button is pressed.
        Start-Sleep -Milliseconds 2500

        # Tab to the Button (list -> name -> Button) and press it: the app calls SetFilter now.
        Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x09
        Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x09
        Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x20

        $first = Wait-Until -TimeoutSeconds 10 -Condition {
            (Get-DialogLog -ProcessId $probePid).Contains('of 2 hidden')
        }
        $dllLog = Get-DialogLog -ProcessId $probePid
        [void](Assert-True -Condition $first -Label 'SetFilter while open filtered the listing on screen' -Detail 'a "... of 2 hidden" FilterCheck line')
        [void](Assert-Contains -Text $dllLog -Needle 'of 2 hidden' -Label 'the first filter hid both files (of 2 hidden)')

        # (a file arrives while the dialog is open: the watcher's patch is filtered too)
        Set-Content -LiteralPath (Join-Path $dir 'c.txt') -Value 'c'
        $second = Wait-Until -TimeoutSeconds 10 -Condition {
            (Get-DialogLog -ProcessId $probePid).Contains('of 3 hidden')
        }
        $dllLog = Get-DialogLog -ProcessId $probePid
        [void](Assert-True -Condition $second -Label 'the watcher''s new file was filtered too' -Detail 'a "... of 3 hidden" FilterCheck line')
        [void](Assert-Contains -Text $dllLog -Needle 'of 3 hidden' -Label 'the new file was put to the filter (of 3 hidden)')
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    if ($probe) { Stop-ProbePicker -Probe $probe }
    if ($global:SmokeFailures -gt 0) { Show-SmokeDiagnostics -Probe $probe -PickerProcessId $pickerPid }
    Remove-SmokeWorkspace -Path $workspace
}

if ($skipReason) { Skip-Smoke -Name $name -Reason $skipReason }
Complete-Smoke -Name $name
