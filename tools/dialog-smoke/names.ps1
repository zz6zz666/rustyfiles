# The name box's own check (`FOS_NOVALIDATE` and the create test) and Windows' trailing-dot
# rules, in Save and in Open. Posted keys only; no pointer is needed.
#
# The write/create tests (a folder that cannot be written, then FOS_NOTESTFILECREATE) live in
# refusals.ps1, where the ACL setup already is.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'names'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null
$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null

$script:lastNamePickerId = 0
$script:lastNameLog = ''
$skipReason = $null

# Saves/opens with the given probe arguments: Tab from the list into the name box, Enter.
# Returns @{ Found; Answered; MessageShown; Log }. With -ExpectMessage the picker's message is
# waited for (the picker's log says it came: the smoke's solid background draws it as an overlay,
# not a window), its OK is pressed, and then the dialog is cancelled.
function Invoke-NameCase {
    param([string[]]$Arguments, [string]$Tag, [switch]$ExpectMessage)

    $p = Start-ProbePicker -Arguments $Arguments -Tag "names-$Tag"
    $script:lastNameLog = $p.LogPath
    try {
        if (-not $p.Found) { return @{ Found = $false; Answered = $false; MessageShown = $false; Log = '' } }
        $script:lastNamePickerId = $p.Picker.Id
        Start-Sleep -Milliseconds 900
        Invoke-PickerKey -Hwnd $p.Hwnd -Vk 0x09    # list -> name box
        Invoke-PickerKey -Hwnd $p.Hwnd -Vk 0x0D    # Enter: Save / Open
        if ($ExpectMessage) {
            $prompt = Wait-PickerPrompt -Hwnd $p.Hwnd -ProcessId $p.Picker.Id -Markers @('app picker: message:') -TimeoutSeconds 3
            if (-not $prompt.Shown) {
                # (the first keys can be too early for a cold window: press again)
                Invoke-PickerKey -Hwnd $p.Hwnd -Vk 0x09
                Invoke-PickerKey -Hwnd $p.Hwnd -Vk 0x0D
                $prompt = Wait-PickerPrompt -Hwnd $p.Hwnd -ProcessId $p.Picker.Id -Markers @('app picker: message:')
            }
            if ($prompt.Shown) {
                Invoke-PickerKey -Hwnd $prompt.Hwnd -Vk 0x0D -DelayMs 400    # the message's OK
                Start-Sleep -Milliseconds 300
            }
            $p.Probe.Refresh()
            $answered = $p.Probe.HasExited
            if (-not $answered) {
                Invoke-PickerKey -Hwnd $p.Hwnd -Vk 0x1B -DelayMs 300          # Escape: cancel
                [void](Wait-Until -TimeoutSeconds 6 -Condition { $p.Probe.HasExited })
            }
            return @{
                Found        = $true
                Answered     = $answered
                MessageShown = $prompt.Shown
                Log          = (Get-ProbeLog -Path $p.LogPath)
            }
        }
        $answered = Wait-Until -TimeoutSeconds 6 -Condition { $p.Probe.HasExited }
        return @{
            Found        = $true
            Answered     = $answered
            MessageShown = $false
            Log          = (Get-ProbeLog -Path $p.LogPath)
        }
    } finally {
        Stop-ProbePicker -Probe $p
    }
}

try {
    $bad = Join-Path $workspace 'rf-bad<name>.txt'

    Write-Host '--- an invalid name, validation on: a message, then the dialog stays ---'
    $a = Invoke-NameCase -Arguments @('--plain', '--save', "--name=$bad") -Tag 'invalid' -ExpectMessage
    if (-not $a.Found) {
        $skipReason = 'the picker window did not appear'
    } else {
        [void](Assert-True -Condition $a.MessageShown -Label 'the invalid name is explained in a message')
        [void](Assert-True -Condition (-not $a.Answered) -Label 'the invalid name was not answered' -Detail 'the Save dialog stays open')
        [void](Assert-Contains -Text $a.Log -Needle 'Show -> Error' -Label 'the dialog stays until it is cancelled')
    }

    if (-not $skipReason) {
    Write-Host '--- the same name with FOS_NOVALIDATE | FOS_NOTESTFILECREATE: answered ---'
    $b = Invoke-NameCase -Arguments @('--plain', '--save', "--name=$bad", '--no-validate', '--no-test-create') -Tag 'novalidate'
    if (-not $b.Found) { Add-SmokeFailure 'no picker for the FOS_NOVALIDATE case' }
    else {
        [void](Assert-True -Condition $b.Answered -Label 'FOS_NOVALIDATE answered it as typed')
        [void](Assert-Contains -Text $b.Log -Needle 'Show -> Ok')
    }

    Write-Host '--- a relative path in the box: answered under the open folder ---'
    $subRoot = Join-Path $workspace 'sub-root'
    New-Item -ItemType Directory -Path (Join-Path $subRoot 'sub') -Force | Out-Null
    $e = Invoke-NameCase -Arguments @('--plain', '--save', '--name=sub\file.txt', "--folder=$subRoot") -Tag 'relative'
    if (-not $e.Found) { Add-SmokeFailure 'no picker for the relative-path case' }
    else {
        [void](Assert-True -Condition $e.Answered -Label 'a relative path was answered')
        [void](Assert-Match -Text $e.Log -Regex 'result: .*\\sub\\file\.txt\r?$' -Label 'the relative path answers ...\sub\file.txt')
    }

    Write-Host '--- a name ending in a dot: answered with the dot dropped ---'
    $dot = Join-Path $workspace 'rf-dot.txt.'
    $f = Invoke-NameCase -Arguments @('--plain', '--save', "--name=$dot") -Tag 'dot'
    if (-not $f.Found) { Add-SmokeFailure 'no picker for the trailing-dot Save case' }
    else {
        [void](Assert-True -Condition $f.Answered -Label 'the trailing-dot name was answered')
        [void](Assert-Match -Text $f.Log -Regex 'result: .*\\rf-dot\.txt\r?$' -Label 'the trailing dot is dropped, as Windows does')
    }

    Write-Host '--- an Open dialog''s invalid name: a message, then the dialog stays ---'
    $openRoot = Join-Path $workspace 'open-root'
    New-Item -ItemType Directory -Path $openRoot -Force | Out-Null
    Set-Content -LiteralPath (Join-Path $openRoot 'a.txt') -Value 'x'
    $g = Invoke-NameCase -Arguments @('--plain', '--name=bad<name>.txt', "--folder=$openRoot") -Tag 'open-invalid' -ExpectMessage
    if (-not $g.Found) { Add-SmokeFailure 'no picker for the invalid Open case' }
    else {
        [void](Assert-True -Condition $g.MessageShown -Label 'the invalid Open name is explained in a message')
        [void](Assert-True -Condition (-not $g.Answered) -Label 'the invalid name was not answered in Open')
    }

    Write-Host '--- the same Open with a trailing dot: a.txt is opened ---'
    $h = Invoke-NameCase -Arguments @('--plain', '--name=a.txt.', "--folder=$openRoot") -Tag 'open-dot'
    if (-not $h.Found) { Add-SmokeFailure 'no picker for the trailing-dot Open case' }
    else {
        [void](Assert-True -Condition $h.Answered -Label 'a.txt. was answered')
        [void](Assert-Match -Text $h.Log -Regex 'result: .*\\a\.txt\r?$' -Label 'the dot is dropped and a.txt is opened')
    }

    Write-Host '--- an Open name that is not there: a message, no answer ---'
    $o = Invoke-NameCase -Arguments @('--plain', '--name=missing.txt', "--folder=$openRoot") -Tag 'open-missing' -ExpectMessage
    if (-not $o.Found) { Add-SmokeFailure 'no picker for the missing Open case' }
    else {
        [void](Assert-True -Condition $o.MessageShown -Label 'the missing Open file is explained in a message')
        [void](Assert-True -Condition (-not $o.Answered) -Label 'the missing Open file is not answered')
    }

    Write-Host '--- a Save name whose folder is not there: a message, no answer ---'
    $missingParent = Join-Path $workspace 'no-such-folder\file.txt'
    $s = Invoke-NameCase -Arguments @('--plain', '--save', "--name=$missingParent") -Tag 'save-missing-parent' -ExpectMessage
    if (-not $s.Found) { Add-SmokeFailure 'no picker for the missing Save folder case' }
    else {
        [void](Assert-True -Condition $s.MessageShown -Label 'the missing Save folder is explained in a message')
        [void](Assert-True -Condition (-not $s.Answered) -Label 'the missing Save folder is not answered')
    }
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    if ($global:SmokeFailures -gt 0) { Show-SmokeDiagnostics -PickerProcessId $script:lastNamePickerId -ProbeLogPath $script:lastNameLog }
    Remove-SmokeWorkspace -Path $workspace
}

if ($skipReason) { Skip-Smoke -Name $name -Reason $skipReason }
Complete-Smoke -Name $name
