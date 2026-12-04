# A genuinely held file and the app's sharing answer. Windows asks OnShareViolation only when
# FOS_SHAREAWARE is set: the probe accepts notepad.exe, refuses win.ini, and leaves the other
# names to the dialog's own "file is in use" message. Without the bit (or with a DEFAULT
# answer) the dialog shows that message and stays. Posted keys only; the handle is released in
# finally.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'share'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null
$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null

$active = $null
$lastPickerId = 0

<#
Creates <Dir>/<FileName>, holds it with FileShare.None, opens the folder, selects the only row
with Down and presses Enter. When -ExpectAsked, waits for OnShareViolation; when -ExpectMessage,
waits for the picker's own message and dismisses it. Returns the probe log while the picker is
still up.
#>
function Invoke-ShareCase {
    param(
        [string]$Dir,
        [string]$FileName,
        [string[]]$ProbeArguments,
        [bool]$ExpectAsked,
        [bool]$ExpectAnswered,
        [bool]$ExpectMessage,
        [string]$Tag
    )

    New-Item -ItemType Directory -Path $Dir -Force | Out-Null
    $file = Join-Path $Dir $FileName
    Set-Content -LiteralPath $file -Value 'locked for the dialog test' -NoNewline
    $lock = [System.IO.File]::Open($file, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::None)
    $probe = $null
    $script:active = $null
    try {
        $probe = Start-ProbePicker -Arguments $ProbeArguments -Tag "share-$Tag"
        $script:active = $probe
        $script:lastShareLog = $probe.LogPath
        if (-not $probe.Found) { return $null }
        $script:lastSharePickerId = $probe.Picker.Id
        # The folder listing has to be on screen before Down can select its only file.
        Start-Sleep -Milliseconds 2500
        Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x28 -Extended    # Down: the only file
        Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x0D              # Enter: open (pick) it

        $messageShown = $false
        if ($ExpectAnswered) {
            [void](Wait-Until -TimeoutSeconds 10 -Condition { $probe.Probe.HasExited })
        } else {
            if ($ExpectAsked) {
                [void](Wait-Until -TimeoutSeconds 8 -Condition {
                    (Get-ProbeLog -Path $probe.LogPath).Contains('event OnShareViolation')
                })
            }
            if ($ExpectMessage) {
                $prompt = Wait-PickerPrompt -Hwnd $probe.Hwnd -ProcessId $probe.Picker.Id -Markers @('app picker: message:') -TimeoutSeconds 8
                $messageShown = $prompt.Shown
                if ($prompt.Shown) {
                    Invoke-PickerKey -Hwnd $prompt.Hwnd -Vk 0x0D -DelayMs 400    # the message's OK
                    Start-Sleep -Milliseconds 300
                }
            }
        }
        $probe.Probe.Refresh()
        return [pscustomobject]@{
            Log          = (Get-ProbeLog -Path $probe.LogPath)
            Alive        = (-not $probe.Probe.HasExited)
            MessageShown = $messageShown
            Picker       = $probe.Picker.Id
        }
    } finally {
        if ($probe) { Stop-ProbePicker -Probe $probe }
        $script:active = $null
        $lock.Dispose()
    }
}

$script:lastSharePickerId = 0
$script:lastShareLog = ''
$skipReason = $null
try {
    Write-Host '--- FOS_SHAREAWARE, held notepad.exe: OnShareViolation, ACCEPT answers ---'
    $accept = Invoke-ShareCase -Dir (Join-Path $workspace 'accept') -FileName 'notepad.exe' `
        -ProbeArguments @("--folder=$(Join-Path $workspace 'accept')", '--share-aware') `
        -ExpectAsked $true -ExpectAnswered $true -ExpectMessage $false -Tag 'accept'
    if ($null -eq $accept) {
        $skipReason = 'the picker window did not appear'
    } else {
        [void](Assert-Contains -Text $accept.Log -Needle 'event OnShareViolation' -Label 'the held file asked OnShareViolation')
        [void](Assert-Contains -Text $accept.Log -Needle 'notepad.exe' -Label 'the app was asked about notepad.exe')
        [void](Assert-Contains -Text $accept.Log -Needle 'Show -> Ok' -Label 'the accepted sharing violation answers the app')
        [void](Assert-Match -Text $accept.Log -Regex 'result: .*notepad\.exe\r?$' -Label 'the answer is the held file')
    }

    if (-not $skipReason) {
    Write-Host '--- FOS_SHAREAWARE, held win.ini: OnShareViolation, REFUSE keeps the dialog open ---'
    $refuseDir = Join-Path $workspace 'refuse'
    $refuse = Invoke-ShareCase -Dir $refuseDir -FileName 'win.ini' `
        -ProbeArguments @("--folder=$refuseDir", '--share-aware') `
        -ExpectAsked $true -ExpectAnswered $false -ExpectMessage $false -Tag 'refuse'
    if ($null -eq $refuse) {
        Add-SmokeFailure 'no dialog for the refused share case'
    } else {
        [void](Assert-Contains -Text $refuse.Log -Needle 'event OnShareViolation' -Label 'the refused file asked OnShareViolation')
        [void](Assert-True -Condition $refuse.Alive -Label 'a refused sharing violation keeps the dialog open')
        [void](Assert-NotContains -Text $refuse.Log -Needle 'Show -> Ok' -Label 'the refused sharing violation does not answer the app')
    }

    Write-Host '--- no FOS_SHAREAWARE: the dialog message, no app question ---'
    $plainDir = Join-Path $workspace 'plain'
    $plain = Invoke-ShareCase -Dir $plainDir -FileName 'notepad.exe' `
        -ProbeArguments @("--folder=$plainDir") `
        -ExpectAsked $false -ExpectAnswered $false -ExpectMessage $true -Tag 'plain'
    if ($null -eq $plain) {
        Add-SmokeFailure 'no dialog for the no-FOS_SHAREAWARE case'
    } else {
        [void](Assert-NotContains -Text $plain.Log -Needle 'event OnShareViolation' -Label 'without FOS_SHAREAWARE the app is not asked')
        [void](Assert-True -Condition $plain.MessageShown -Label 'the dialog says the file is in use')
        [void](Assert-True -Condition $plain.Alive -Label 'the file-in-use message keeps the dialog open')
        [void](Assert-NotContains -Text $plain.Log -Needle 'Show -> Ok' -Label 'the held file is not answered')
    }

    Write-Host '--- FOS_SHAREAWARE, DEFAULT answer: the dialog message ---'
    $defaultDir = Join-Path $workspace 'default'
    $default = Invoke-ShareCase -Dir $defaultDir -FileName 'held.dat' `
        -ProbeArguments @("--folder=$defaultDir", '--share-aware') `
        -ExpectAsked $true -ExpectAnswered $false -ExpectMessage $true -Tag 'default'
    if ($null -eq $default) {
        Add-SmokeFailure 'no dialog for the DEFAULT share case'
    } else {
        [void](Assert-Contains -Text $default.Log -Needle 'event OnShareViolation' -Label 'the app is asked under FOS_SHAREAWARE')
        [void](Assert-True -Condition $default.MessageShown -Label 'a DEFAULT answer falls back to the dialog message')
        [void](Assert-True -Condition $default.Alive -Label 'the DEFAULT message keeps the dialog open')
        [void](Assert-NotContains -Text $default.Log -Needle 'Show -> Ok' -Label 'the DEFAULT answer does not return the file')
    }
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    if ($script:active) { Stop-ProbePicker -Probe $script:active }
    if ($global:SmokeFailures -gt 0) { Show-SmokeDiagnostics -PickerProcessId $script:lastSharePickerId -ProbeLogPath $script:lastShareLog }
    Remove-SmokeWorkspace -Path $workspace
}

if ($skipReason) { Skip-Smoke -Name $name -Reason $skipReason }
Complete-Smoke -Name $name
