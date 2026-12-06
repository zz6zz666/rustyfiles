# The Save dialog's questions: OnOverwrite (the probe refuses win.ini and accepts
# explorer.exe) and FOS_CREATEPROMPT (Enter creates, Escape declines, and the file is left for
# the app either way). Posted keys only.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'save-flow'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null
$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null
$createFolder = Join-Path $workspace 'create'
New-Item -ItemType Directory -Path $createFolder -Force | Out-Null

$active = $null
$pickerPid = 0

# Enters the name (Tab from the list) and presses Save.
function Invoke-SaveKey {
    param([IntPtr]$Hwnd)
    Invoke-PickerKey -Hwnd $Hwnd -Vk 0x09
    Invoke-PickerKey -Hwnd $Hwnd -Vk 0x0D
}

function Invoke-OverwriteCase {
    param([string]$Path, [bool]$Answered, [string]$Tag)

    $probe = Start-ProbePicker -Arguments @('--plain', '--save', "--name=$Path") -Tag "save-$Tag"
    $script:active = $probe
    $script:lastSaveLog = $probe.LogPath
    try {
        if (-not $probe.Found) { return $false }
        $script:activePickerPid = $probe.Picker.Id
        Start-Sleep -Milliseconds 1200
        Invoke-SaveKey -Hwnd $probe.Hwnd
        # (the first keys can be too early for a cold window: press again when nothing was seen)
        if (-not (Wait-Until -TimeoutSeconds 4 -Condition {
            $probe.Probe.HasExited -or (Get-ProbeLog -Path $probe.LogPath).Contains('event OnOverwrite')
        })) {
            Invoke-SaveKey -Hwnd $probe.Hwnd
        }

        if ($Answered) {
            [void](Wait-Until -TimeoutSeconds 12 -Condition { $probe.Probe.HasExited })
            $text = Get-ProbeLog -Path $probe.LogPath
            [void](Assert-Contains -Text $text -Needle 'event OnOverwrite' -Label "OnOverwrite is asked ($Tag)")
            [void](Assert-Contains -Text $text -Needle 'Show -> Ok' -Label "the accepted overwrite answers the app ($Tag)")
        } else {
            [void](Wait-Until -TimeoutSeconds 8 -Condition { (Get-ProbeLog -Path $probe.LogPath).Contains('event OnOverwrite') })
            $probe.Probe.Refresh()
            $text = Get-ProbeLog -Path $probe.LogPath
            [void](Assert-Contains -Text $text -Needle 'event OnOverwrite' -Label "OnOverwrite is asked ($Tag)")
            [void](Assert-True -Condition (-not $probe.Probe.HasExited) -Label "a refused overwrite keeps the dialog open ($Tag)")
            [void](Assert-NotContains -Text $text -Needle 'Show -> Ok' -Label "the refused overwrite does not answer ($Tag)")
        }
    } finally {
        Stop-ProbePicker -Probe $probe
        $script:active = $null
    }
    return $true
}

function Invoke-CreatePromptCase {
    param([bool]$Cancel, [string]$Tag)

    $target = Join-Path $createFolder "rf-create-$Tag.txt"
    Remove-Item -LiteralPath $target -ErrorAction SilentlyContinue
    $probe = Start-ProbePicker -Arguments @('--plain', '--save', "--name=$target", "--folder=$createFolder", '--create-prompt') -Tag "create-$Tag"
    $script:active = $probe
    $script:lastSaveLog = $probe.LogPath
    try {
        if (-not $probe.Found) { return $false }
        $script:activePickerPid = $probe.Picker.Id
        Start-Sleep -Milliseconds 1200
        Invoke-SaveKey -Hwnd $probe.Hwnd

        # The question is an overlay inside the picker on a solid background, and a window of its
        # own over glass; the picker's log says it came either way.
        $prompt = Wait-PickerPrompt -Hwnd $probe.Hwnd -ProcessId $probe.Picker.Id -Markers @('app picker: create prompt for') -TimeoutSeconds 3
        if (-not $prompt.Shown) {
            # (the first keys can be too early for a cold window: press again)
            Invoke-SaveKey -Hwnd $probe.Hwnd
            $prompt = Wait-PickerPrompt -Hwnd $probe.Hwnd -ProcessId $probe.Picker.Id -Markers @('app picker: create prompt for')
        }
        [void](Assert-True -Condition $prompt.Shown -Label 'the create question is shown')

        if ($Cancel) {
            Invoke-PickerKey -Hwnd $prompt.Hwnd -Vk 0x1B    # Escape: the question is answered no
            # (Escape puts the question away without running its Cancel button, so there is no
            # log line to wait for; one focus change is all it takes)
            Start-Sleep -Milliseconds 400
            $probe.Probe.Refresh()
            $text = Get-ProbeLog -Path $probe.LogPath
            [void](Assert-True -Condition (-not $probe.Probe.HasExited) -Label 'declining the create prompt leaves the dialog open')
            [void](Assert-NotContains -Text $text -Needle 'Show -> Ok' -Label 'declining the create prompt does not answer the app')
        } else {
            # (the question has just been drawn: a retry in case the first Enter is too early)
            for ($k = 0; $k -lt 3; $k++) {
                $probe.Probe.Refresh()
                if ($probe.Probe.HasExited) { break }
                Invoke-PickerKey -Hwnd $prompt.Hwnd -Vk 0x0D -DelayMs 400
                [void](Wait-Until -TimeoutSeconds 3 -Condition { $probe.Probe.HasExited })
            }
            [void](Wait-Until -TimeoutSeconds 10 -Condition { $probe.Probe.HasExited })
            $text = Get-ProbeLog -Path $probe.LogPath
            [void](Assert-True -Condition $probe.Probe.HasExited -Label 'Create answers the dialog')
            [void](Assert-Contains -Text $text -Needle 'Show -> Ok' -Label 'Create answers with Ok')
            [void](Assert-True -Condition (-not (Test-Path -LiteralPath $target)) -Label 'the dialog must not create the file itself' -Detail "no file at $target")
        }
    } finally {
        Stop-ProbePicker -Probe $probe
        $script:active = $null
    }
    return $true
}

$script:activePickerPid = 0
$script:lastSaveLog = ''
$skipReason = $null
try {
    Write-Host '--- an existing file the probe refuses (win.ini): the dialog stays ---'
    $first = Invoke-OverwriteCase -Path 'C:\Windows\win.ini' -Answered $false -Tag 'refuse'
    if (-not $first) { $skipReason = 'the picker window did not appear' }

    if (-not $skipReason) {
        Write-Host '--- an existing file the probe accepts (explorer.exe): answered ---'
        if (-not (Invoke-OverwriteCase -Path 'C:\Windows\explorer.exe' -Answered $true -Tag 'accept')) {
            Add-SmokeFailure 'no picker for the accepted-overwrite case'
        }

        Write-Host '--- FOS_CREATEPROMPT: Enter creates ---'
        if (-not (Invoke-CreatePromptCase -Cancel $false -Tag 'create')) {
            Add-SmokeFailure 'no picker for the create-prompt case'
        }

        Write-Host '--- FOS_CREATEPROMPT: Escape declines, the dialog stays ---'
        if (-not (Invoke-CreatePromptCase -Cancel $true -Tag 'decline')) {
            Add-SmokeFailure 'no picker for the declined create-prompt case'
        }
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    if ($script:active) { Stop-ProbePicker -Probe $script:active }
    if ($global:SmokeFailures -gt 0) { Show-SmokeDiagnostics -PickerProcessId $script:activePickerPid -ProbeLogPath $script:lastSaveLog }
    Remove-SmokeWorkspace -Path $workspace
}

if ($skipReason) { Skip-Smoke -Name $name -Reason $skipReason }
Complete-Smoke -Name $name
