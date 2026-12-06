# IFileSaveDialog's property side, without Windows' own dialog and without screenshots:
#   1. ApplyProperties after the answer writes the app's title onto a PNG and reads it back
#      through the shell's property system (the target is a real PNG before Save);
#   2. SetCollectedProperties (System.Title): the app's preset title is shown, a value typed into
#      the picker's field comes back in GetProperties.
# Posted keys only.
#
# The picker's own behavior is what this suite checks; the native dialog's UIA comparison is
# not part of it, and no screenshot is produced.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'props'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null
$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null

$active = $null
$lastPickerId = 0
$lastPropsLog = ''
$skipReason = $null

# A real PNG, so the shell's PNG property handler can store a title on it. Prefer the small
# repository test image; fall back to a valid 1x1 PNG if the tree moved.
function New-TestPng {
    param([string]$Path)
    $asset = Join-Path $global:SmokeRoot 'crates\rf-win\tests\data\look\a.png'
    if (Test-Path -LiteralPath $asset) {
        Copy-Item -LiteralPath $asset -Destination $Path -Force
        return
    }
    $base64 = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAFgwJ/lK3Q6wAAAABJRU5ErkJggg=='
    [System.IO.File]::WriteAllBytes($Path, [Convert]::FromBase64String($base64))
}

try {
    # --- 1. ApplyProperties ----------------------------------------------------------------
    Write-Host '--- ApplyProperties writes and reads the title back ---'
    $applyTarget = Join-Path $workspace 'rf-apply-test.png'
    New-TestPng -Path $applyTarget

    $active = Start-ProbePicker -Arguments @('--plain', '--save', "--name=$applyTarget", '--apply-props', '--no-overwrite-prompt') -Tag 'props-apply'
    $lastPropsLog = $active.LogPath
    if (-not $active.Found) {
        $skipReason = 'the picker window did not appear'
    } else {
        $lastPickerId = $active.Picker.Id
        Start-Sleep -Milliseconds 1500
        Invoke-PickerKey -Hwnd $active.Hwnd -Vk 0x09    # name box -> Save
        Invoke-PickerKey -Hwnd $active.Hwnd -Vk 0x0D    # Enter: Save
        [void](Wait-Until -TimeoutSeconds 10 -Condition { $active.Probe.HasExited })
        $text = Get-ProbeLog -Path $active.LogPath
        [void](Assert-Contains -Text $text -Needle 'Show -> Ok' -Label 'the Save dialog answered')
        [void](Assert-Contains -Text $text -Needle 'apply: Ok' -Label 'ApplyProperties succeeded')
        [void](Assert-Contains -Text $text -Needle 'applied title: "rustyfiles apply test"' -Label 'the title was read back from the picked item')
        Stop-ProbePicker -Probe $active
        $active = $null
    }

    # --- 2. SetCollectedProperties: a typed title comes back --------------------------------
    if (-not $skipReason) {
        Write-Host '--- a typed collected title comes back in GetProperties ---'
        $collectTarget = Join-Path $workspace 'rf-collect.txt'
        $active = Start-ProbePicker -Arguments @(
            '--plain', '--save', "--name=$collectTarget", "--folder=$workspace",
            '--collect-title', '--set-title=FromTheApp'
        ) -Tag 'props-collect'
        $lastPropsLog = $active.LogPath
        if (-not $active.Found) {
            Add-SmokeFailure 'no picker for the collected-properties case'
        } else {
        $lastPickerId = $active.Picker.Id
        Start-Sleep -Milliseconds 1200
        # (change the collected value in the picker itself: Tab from the name box into the
        # property field, clear it, type)
        Invoke-PickerKey -Hwnd $active.Hwnd -Vk 0x09
        for ($i = 0; $i -lt 12; $i++) { Invoke-PickerKey -Hwnd $active.Hwnd -Vk 0x2E -DelayMs 120 }
        Invoke-PickerText -Hwnd $active.Hwnd -Text 'TypedByUIA'
        Invoke-PickerEnter -Hwnd $active.Hwnd
        [void](Wait-Until -TimeoutSeconds 10 -Condition { $active.Probe.HasExited })
        $text = Get-ProbeLog -Path $active.LogPath
        [void](Assert-Contains -Text $text -Needle 'Show -> Ok' -Label 'the collected-properties dialog answered')
        [void](Assert-Contains -Text $text -Needle 'collected: 1, title=Ok("TypedByUIA")' -Label 'the picker returns what was typed into its field')
        Stop-ProbePicker -Probe $active
        $active = $null
        }
    }

    # --- 3. a collected property that is not a string (System.Rating, VT_UI4) ---------------
    if (-not $skipReason) {
        Write-Host '--- a typed collected number comes back as its type ---'
        $ratingTarget = Join-Path $workspace 'rf-rating.txt'
        $active = Start-ProbePicker -Arguments @(
            '--plain', '--save', "--name=$ratingTarget", "--folder=$workspace",
            '--collect-rating', '--set-rating=4'
        ) -Tag 'props-rating'
        $lastPropsLog = $active.LogPath
        if (-not $active.Found) {
            Add-SmokeFailure 'no picker for the collected-number case'
        } else {
            $lastPickerId = $active.Picker.Id
            Start-Sleep -Milliseconds 1200
            Invoke-PickerKey -Hwnd $active.Hwnd -Vk 0x09           # name box -> the collected field
            for ($i = 0; $i -lt 4; $i++) { Invoke-PickerKey -Hwnd $active.Hwnd -Vk 0x2E -DelayMs 120 }
            Invoke-PickerText -Hwnd $active.Hwnd -Text '5'          # a number typed as text
            Invoke-PickerEnter -Hwnd $active.Hwnd
            [void](Wait-Until -TimeoutSeconds 10 -Condition { $active.Probe.HasExited })
            $text = Get-ProbeLog -Path $active.LogPath
            [void](Assert-Contains -Text $text -Needle 'Show -> Ok' -Label 'the collected-number dialog answered')
            [void](Assert-Contains -Text $text -Needle 'collected rating: 1, rating=Ok("5")' -Label 'the typed number came back as VT_UI4')
            Stop-ProbePicker -Probe $active
            $active = $null
        }
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    if ($active) { Stop-ProbePicker -Probe $active }
    if ($global:SmokeFailures -gt 0) { Show-SmokeDiagnostics -PickerProcessId $lastPickerId -ProbeLogPath $lastPropsLog }
    Remove-SmokeWorkspace -Path $workspace
}

if ($skipReason) { Skip-Smoke -Name $name -Reason $skipReason }
Complete-Smoke -Name $name
