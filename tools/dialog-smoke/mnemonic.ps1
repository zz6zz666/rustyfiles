# Alt + the letter an app's label marks (`AddPushButton(id, "&Press me")`): the button is
# pressed, the check box toggled, as in Windows' own dialog; an unmarked letter does nothing.
# The picker reads Alt from its thread's keyboard state, so it must be the real foreground
# window. Needs an interactive desktop; each phase SKIPs if the front cannot be obtained.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'mnemonic'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null

if (-not (Test-DesktopAvailable)) {
    Skip-Smoke -Name $name -Reason 'no interactive desktop (Alt mnemonics need the foreground)'
}

$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null

# Runs one probe with $Arguments, presses Alt+$Vk, and returns @{ Skipped; Log; Alive }.
function Invoke-MnemonicPhase {
    param([string[]]$Arguments, [int]$Vk, [string]$Tag)

    $probe = Start-ProbePicker -Arguments $Arguments -Tag "mnemonic-$Tag"
    try {
        if (-not $probe.Found) { return @{ Skipped = $true; Log = ''; Alive = $false } }
        # (the picker has to hold the front: a background process may take it only while
        # attached to the thread that has it now)
        if (-not (Set-PickerForeground -Hwnd $probe.Hwnd -TimeoutSeconds 5)) {
            return @{ Skipped = $true; Log = ''; Alive = $false }
        }
        Start-Sleep -Milliseconds 900
        [void](Invoke-AltKey -Hwnd $probe.Hwnd -Vk $Vk)
        Start-Sleep -Milliseconds 1200
        return @{
            Skipped = $false
            Log     = (Get-ProbeLog -Path $probe.LogPath)
            Alive   = (-not $probe.Probe.HasExited)
        }
    } finally {
        Stop-ProbePicker -Probe $probe
    }
}

$skipped = 0
try {
    Write-Host '--- Alt+P on a push button labelled "&Press me" ---'
    $a = Invoke-MnemonicPhase -Arguments @('--only=push', '--mnemonics') -Vk 0x50 -Tag 'p'
    if ($a.Skipped) { $skipped++ }
    else { [void](Assert-Contains -Text $a.Log -Needle 'event OnButtonClicked id=10' -Label 'the mnemonic pressed the button') }

    Write-Host '--- Alt+T on a check box labelled "&Toggle me" ---'
    $b = Invoke-MnemonicPhase -Arguments @('--only=check', '--mnemonics') -Vk 0x54 -Tag 't'
    if ($b.Skipped) { $skipped++ }
    else { [void](Assert-Contains -Text $b.Log -Needle 'event OnCheckButtonToggled id=11 checked=true' -Label 'the mnemonic toggled the check box') }

    Write-Host '--- Alt+Z, which no label marks: nothing happens ---'
    $c = Invoke-MnemonicPhase -Arguments @('--only=push', '--mnemonics') -Vk 0x5A -Tag 'z'
    if ($c.Skipped) { $skipped++ }
    else {
        [void](Assert-True -Condition $c.Alive -Label 'an unmarked letter leaves the dialog open')
        [void](Assert-NotContains -Text $c.Log -Needle 'event OnButtonClicked' -Label 'an unmarked letter does nothing')
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    Remove-SmokeWorkspace -Path $workspace
}

if ($global:SmokeFailures -gt 0) { Complete-Smoke -Name $name }
if ($skipped -gt 0) { Skip-Smoke -Name $name -Reason "the desktop did not give the picker the keyboard ($skipped phase(s))" }
Complete-Smoke -Name $name
