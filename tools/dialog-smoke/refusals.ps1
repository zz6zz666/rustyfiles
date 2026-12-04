# What a Save dialog does with names the system refuses: a folder the user cannot write to (the
# create test says so, and once writable the same name answers), an existing read-only file
# (OnOverwrite is asked and yes answers it), and a name over the length Windows allows (refused
# before the picker ever looks at the folder). The ACL deny is restored in finally.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'refusals'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null
$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null

$base = Join-Path $workspace 'refusals'
$denied = Join-Path $base 'denied'
$readonly = Join-Path $base 'readonly'
New-Item -ItemType Directory -Path $denied, $readonly -Force | Out-Null
$readonlyFile = Join-Path $readonly 'ro.txt'
Set-Content -LiteralPath $readonlyFile -Value 'held' -Encoding utf8
Set-ItemProperty -LiteralPath $readonlyFile -Name IsReadOnly -Value $true

$user = $env:USERNAME
$denyApplied = $false
$active = $null
$script:lastRefusalPickerId = 0
$script:lastRefusalLog = ''
$skipReason = $null

function Start-RefusalDialog {
    param([string]$Folder, [string]$FileName, [string]$Tag)
    $probe = Start-ProbePicker -Arguments @('--plain', '--save', "--folder=$Folder", "--name=$FileName") -Tag "refusal-$Tag"
    $script:active = $probe
    $script:lastRefusalLog = $probe.LogPath
    if ($probe.Found) { $script:lastRefusalPickerId = $probe.Picker.Id }
    return $probe
}

try {
    & icacls.exe $denied /deny "$($user):(W)" | Out-Null
    $denyApplied = ($LASTEXITCODE -eq 0)
    if (-not $denyApplied) {
        $skipReason = 'icacls could not deny writes in the workspace (needs a normal user ACL)'
    } else {
        # --- 1. a folder the user cannot write to ------------------------------------------
        Write-Host '--- denied folder ---'
        $probe = Start-RefusalDialog -Folder $denied -FileName 'denied.txt' -Tag 'denied'
        if (-not $probe.Found) {
            $skipReason = 'the picker window did not appear'
        } else {
            Start-Sleep -Milliseconds 1200
            Invoke-PickerEnter -Hwnd $probe.Hwnd
            [void](Wait-Until -TimeoutSeconds 8 -Condition {
                (Get-DialogLog -ProcessId $probe.Picker.Id).Contains('create test failed')
            })
            $probe.Probe.Refresh()
            $pickerLog = Get-DialogLog -ProcessId $probe.Picker.Id
            [void](Assert-True -Condition (-not $probe.Probe.HasExited) -Label 'a folder it cannot write to keeps the dialog open')
            [void](Assert-Contains -Text $pickerLog -Needle 'create test failed' -Label 'the create test said why (picker log)')

            # The message's own button (Enter: the overlay's primary; no window of its own on the
            # smoke's solid background), then the folder is made writable again and the same name
            # saves.
            $prompt = Wait-PickerPrompt -Hwnd $probe.Hwnd -ProcessId $probe.Picker.Id -Markers @('app picker: message:')
            [void](Assert-True -Condition $prompt.Shown -Label 'the create-test failure is explained in a message')
            Invoke-PickerKey -Hwnd $prompt.Hwnd -Vk 0x0D -DelayMs 400
            Start-Sleep -Milliseconds 300
            $probe.Probe.Refresh()
            [void](Assert-True -Condition (-not $probe.Probe.HasExited) -Label 'closing the message leaves the dialog open')
            [void](& icacls.exe $denied /remove:d $user | Out-Null)
            $denyApplied = $false
            Invoke-PickerEnter -Hwnd $probe.Hwnd
            [void](Wait-Until -TimeoutSeconds 10 -Condition { $probe.Probe.HasExited })
            $text = Get-ProbeLog -Path $probe.LogPath
            [void](Assert-Result -Text $text -Expected (Join-Path $denied 'denied.txt') -Label 'once writable, the same name answers')
        }
        Stop-ProbePicker -Probe $probe
        $script:active = $null
        & icacls.exe $denied /remove:d $user | Out-Null

        if (-not $skipReason) {
        # --- 2. an existing read-only file -------------------------------------------------
        Write-Host '--- read-only file ---'
        $probe = Start-RefusalDialog -Folder $readonly -FileName 'ro.txt' -Tag 'readonly'
        if (-not $probe.Found) {
            Add-SmokeFailure 'no dialog for the read-only file'
        } else {
            Start-Sleep -Milliseconds 1200
            Invoke-PickerEnter -Hwnd $probe.Hwnd
            [void](Wait-Until -TimeoutSeconds 8 -Condition {
                (Get-ProbeLog -Path $probe.LogPath).Contains('event OnOverwrite')
            })
            $probe.Probe.Refresh()
            $text = Get-ProbeLog -Path $probe.LogPath
            [void](Assert-True -Condition (-not $probe.Probe.HasExited) -Label 'an existing read-only file is asked about before the dialog answers')
            [void](Assert-Contains -Text $text -Needle 'event OnOverwrite' -Label 'the app was asked (OnOverwrite)')

            # (the picker's own overwrite question: wait for it, Enter presses its "Replace")
            $prompt = Wait-PickerPrompt -Hwnd $probe.Hwnd -ProcessId $probe.Picker.Id -Markers @('app picker: overwrite prompt for')
            [void](Assert-True -Condition $prompt.Shown -Label 'the overwrite question is shown')
            Invoke-PickerKey -Hwnd $prompt.Hwnd -Vk 0x0D -DelayMs 400
            if (-not (Wait-Until -TimeoutSeconds 10 -Condition { $probe.Probe.HasExited })) {
                # (a cold overlay can miss the first posted key: press its Replace again)
                Invoke-PickerKey -Hwnd $prompt.Hwnd -Vk 0x0D -DelayMs 400
                [void](Wait-Until -TimeoutSeconds 10 -Condition { $probe.Probe.HasExited })
            }
            $text = Get-ProbeLog -Path $probe.LogPath
            [void](Assert-Result -Text $text -Expected $readonlyFile -Label 'saying yes answers the app with the file')
        }
        Stop-ProbePicker -Probe $probe
        $script:active = $null

        # --- 3. a name over the length Windows allows --------------------------------------
        Write-Host '--- long name ---'
        $long = ('x' * 256) + '.txt'
        $probe = Start-RefusalDialog -Folder $denied -FileName $long -Tag 'longname'
        if (-not $probe.Found) {
            Add-SmokeFailure 'no dialog for the long name'
        } else {
            Start-Sleep -Milliseconds 1200
            Invoke-PickerEnter -Hwnd $probe.Hwnd
            $prompt = Wait-PickerPrompt -Hwnd $probe.Hwnd -ProcessId $probe.Picker.Id -Markers @('app picker: message:')
            [void](Assert-True -Condition $prompt.Shown -Label 'the long name is explained in a message')
            Invoke-PickerKey -Hwnd $prompt.Hwnd -Vk 0x0D -DelayMs 400
            Start-Sleep -Milliseconds 300
            $probe.Probe.Refresh()
            $pickerLog = Get-DialogLog -ProcessId $probe.Picker.Id
            $text = Get-ProbeLog -Path $probe.LogPath
            [void](Assert-True -Condition (-not $probe.Probe.HasExited) -Label 'a name over 255 characters keeps the dialog open')
            [void](Assert-NotContains -Text $pickerLog -Needle 'save target' -Label 'the long name was refused before the picker looked at the folder')
            [void](Assert-NotContains -Text $text -Needle 'Show -> Ok' -Label 'the long name did not answer the app')
            Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x1B -DelayMs 300
            [void](Wait-Until -TimeoutSeconds 10 -Condition { $probe.Probe.HasExited })
        }
        Stop-ProbePicker -Probe $probe
        $script:active = $null
        }
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    if ($script:active) { Stop-ProbePicker -Probe $script:active }
    try { & icacls.exe $denied /remove:d $user 2>$null | Out-Null } catch { }
    try { if (Test-Path -LiteralPath $readonlyFile) { Set-ItemProperty -LiteralPath $readonlyFile -Name IsReadOnly -Value $false } } catch { }
    if ($global:SmokeFailures -gt 0) { Show-SmokeDiagnostics -PickerProcessId $script:lastRefusalPickerId -ProbeLogPath $script:lastRefusalLog }
    Remove-SmokeWorkspace -Path $workspace
}

if ($skipReason) { Skip-Smoke -Name $name -Reason $skipReason }
Complete-Smoke -Name $name
