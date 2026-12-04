# A `.lnk` answered under FOS_STRICTFILETYPES and FOS_NOREADONLYRETURN: both checks are made
# on the link's resolved target, not on the `.lnk` file. A matching writable target answers; a
# target of another type, or a read-only target, shows the dialog's message and stays open.
# Posted keys only.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'shortcut-options'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null
$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null
$dir = Join-Path $workspace 'links'
New-Item -ItemType Directory -Path $dir -Force | Out-Null
$skipReason = $null

<#
Opens the dialog with --name=<Link>, Tabs into the name box and presses Enter. With
-ExpectAnswered waits for the probe to exit; otherwise waits for the picker's message, dismisses
it, and returns whether the dialog is still up. The probe is always stopped in finally.
#>
function Invoke-LinkOptionCase {
    param(
        [string[]]$Arguments,
        [bool]$ExpectAnswered,
        [switch]$ExpectMessage,
        [string]$Tag
    )

    $probe = Start-ProbePicker -Arguments $Arguments -Tag "link-options-$Tag"
    $script:lastLog = $probe.LogPath
    try {
        if (-not $probe.Found) { return $null }
        $script:lastPickerId = $probe.Picker.Id
        Start-Sleep -Milliseconds 1200
        Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x09    # list -> name box
        Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x0D    # Enter: Open

        $messageShown = $false
        $alive = $false
        if ($ExpectAnswered) {
            [void](Wait-Until -TimeoutSeconds 10 -Condition { $probe.Probe.HasExited })
        } else {
            if ($ExpectMessage) {
                $prompt = Wait-PickerPrompt -Hwnd $probe.Hwnd -ProcessId $probe.Picker.Id -Markers @('app picker: message:') -TimeoutSeconds 4
                if (-not $prompt.Shown) {
                    # (the first keys can be too early for a cold window: press again)
                    Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x09
                    Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x0D
                    $prompt = Wait-PickerPrompt -Hwnd $probe.Hwnd -ProcessId $probe.Picker.Id -Markers @('app picker: message:')
                }
                $messageShown = $prompt.Shown
                if ($prompt.Shown) {
                    Invoke-PickerKey -Hwnd $prompt.Hwnd -Vk 0x0D -DelayMs 400    # the message's OK
                    Start-Sleep -Milliseconds 300
                }
            }
            $probe.Probe.Refresh()
            $alive = -not $probe.Probe.HasExited
            if ($alive) {
                Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x1B -DelayMs 300      # Escape: cancel
                [void](Wait-Until -TimeoutSeconds 6 -Condition { $probe.Probe.HasExited })
            }
        }
        return [pscustomobject]@{
            Found        = $true
            Answered     = $probe.Probe.HasExited
            Alive        = $alive
            MessageShown = $messageShown
            Log          = (Get-ProbeLog -Path $probe.LogPath)
        }
    } finally {
        Stop-ProbePicker -Probe $probe
    }
}

$script:lastPickerId = 0
try {
    $txt = Join-Path $dir 'target.txt'
    $png = Join-Path $dir 'picture.png'
    $ro = Join-Path $dir 'read-only.txt'
    [System.IO.File]::WriteAllText($txt, 'text')
    [System.IO.File]::WriteAllText($png, 'png')
    [System.IO.File]::WriteAllText($ro, 'read only')
    [System.IO.File]::SetAttributes($ro, [System.IO.FileAttributes]::ReadOnly)
    $txtLink = Join-Path $dir 'text-link.lnk'
    $pngLink = Join-Path $dir 'picture-link.lnk'
    $roLink = Join-Path $dir 'readonly-link.lnk'
    try {
        $shell = New-Object -ComObject WScript.Shell
        $s = $shell.CreateShortcut($txtLink); $s.TargetPath = $txt; $s.Save()
        $s = $shell.CreateShortcut($pngLink); $s.TargetPath = $png; $s.Save()
        $s = $shell.CreateShortcut($roLink); $s.TargetPath = $ro; $s.Save()
    } catch {
        $skipReason = "WScript.Shell could not make a shortcut: $($_.Exception.Message)"
    }

    if (-not $skipReason) {
        Write-Host '--- a .lnk to a matching readable target: answered as the target ---'
        $ok = Invoke-LinkOptionCase -Arguments @(
            '--plain', '--text-type', '--strict-types', "--name=$txtLink", "--folder=$dir"
        ) -ExpectAnswered $true -Tag 'match'
        if ($null -eq $ok) {
            $skipReason = 'the picker window did not appear'
        } else {
            [void](Assert-True -Condition $ok.Answered -Label 'the matching target answers the dialog')
            [void](Assert-Contains -Text $ok.Log -Needle 'Show -> Ok' -Label 'the dialog answers')
            [void](Assert-Contains -Text $ok.Log -Needle "result: $txt" -Label 'the answer is the link target, not the .lnk')
        }
    }

    if (-not $skipReason) {
        Write-Host '--- FOS_STRICTFILETYPES on the resolved target: a PNG link is refused ---'
        $wrong = Invoke-LinkOptionCase -Arguments @(
            '--plain', '--text-type', '--strict-types', "--name=$pngLink", "--folder=$dir"
        ) -ExpectAnswered $false -ExpectMessage -Tag 'strict'
        if ($null -eq $wrong) {
            Add-SmokeFailure 'no picker for the strict-type shortcut case'
        } else {
            [void](Assert-True -Condition $wrong.MessageShown -Label 'the type mismatch is explained')
            [void](Assert-True -Condition $wrong.Alive -Label 'the mismatched target keeps the dialog open')
            [void](Assert-NotContains -Text $wrong.Log -Needle 'Show -> Ok' -Label 'the mismatched target is not answered')
        }

        Write-Host '--- FOS_NOREADONLYRETURN on the resolved target: a read-only link is refused ---'
        $readonly = Invoke-LinkOptionCase -Arguments @(
            '--plain', '--no-readonly-return', "--name=$roLink", "--folder=$dir"
        ) -ExpectAnswered $false -ExpectMessage -Tag 'readonly'
        if ($null -eq $readonly) {
            Add-SmokeFailure 'no picker for the read-only shortcut case'
        } else {
            [void](Assert-True -Condition $readonly.MessageShown -Label 'the read-only target is explained')
            [void](Assert-True -Condition $readonly.Alive -Label 'the read-only target keeps the dialog open')
            [void](Assert-NotContains -Text $readonly.Log -Needle 'Show -> Ok' -Label 'the read-only target is not answered')
        }
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    if ($global:SmokeFailures -gt 0) { Show-SmokeDiagnostics -PickerProcessId $script:lastPickerId -ProbeLogPath $script:lastLog }
    Remove-SmokeWorkspace -Path $workspace
}

if ($skipReason) { Skip-Smoke -Name $name -Reason $skipReason }
Complete-Smoke -Name $name
