# Folder gating, four phases:
#   1. Up is allowed and Back is refused by the app's OnFolderChanging (the opening folder check
#      is the first OnFolderChanging, so the second navigation is the one refused);
#   2. the app refuses an Up, and the view stays;
#   3. SetNavigationRoot: Up inside the root moves, Up above it is refused (the picker log says
#      "refused (navigation root ...)" and the view stays);
#   4. a tab switch is a folder change too (isolated settings: new_tab_opens = "folder"): a new
#      tab asks and moves, switching back asks and is refused, and Save stays in B.
#
# Navigation uses the same keyboard shortcuts the picker itself binds (Alt+Up, Alt+Left,
# Ctrl+T, Ctrl+Tab), so the scenario does not depend on toolbar pixel positions. Only the final
# Save click uses the pointer. The counters count 'event OnFolderChange' and 'event
# OnFolderChanging' as separate lines and assert deltas, so the refused cases expect no
# accidental OnFolderChanging.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'navigation'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null

if (-not (Test-DesktopAvailable)) {
    Skip-Smoke -Name $name -Reason 'no interactive desktop (navigation needs pointer input and the foreground)'
}

$workspace = New-SmokeWorkspace -Name $name

$backA = Join-Path $workspace 'back\A'
$gate = Join-Path $workspace 'gate'
$gateSub = Join-Path $gate 'SubFolder'
$navRoot = Join-Path $workspace 'nav\Root'
$navInside = Join-Path $navRoot 'Inside'
$tabA = Join-Path $workspace 'tab\A'
$tabB = Join-Path $workspace 'tab\B'
New-Item -ItemType Directory -Path $backA, $gateSub, $navInside, $tabA, $tabB -Force | Out-Null
Set-Content -LiteralPath (Join-Path $tabA 'in-a.txt') -Value 'a' -Encoding utf8
Set-Content -LiteralPath (Join-Path $tabB 'in-b.txt') -Value 'b' -Encoding utf8
New-IsolatedConfig -Workspace $workspace -ExtraSettings @(
    'new_tab_opens = "folder"',
    "new_tab_folder = '$tabB'"
) | Out-Null

$active = $null
$lastPickerId = 0
$lastNavLog = ''
$skipped = 0

function Get-FolderCounts {
    param([string]$LogPath)
    $text = Get-ProbeLog -Path $LogPath
    return [pscustomobject]@{
        Asking  = ([regex]::Matches($text, '(?m)^event OnFolderChanging\r?$')).Count
        Changed = ([regex]::Matches($text, '(?m)^event OnFolderChange\r?$')).Count
    }
}

# Starts the probe, lets it draw, and raises it. $null means the phase must be SKIPped.
function Start-NavProbe {
    param([string[]]$Arguments, [string]$Tag)
    $p = Start-ProbePicker -Arguments $Arguments -Tag "nav-$Tag"
    $script:lastNavLog = $p.LogPath
    if (-not $p.Found) { Stop-ProbePicker -Probe $p; return $null }
    $script:lastPickerId = $p.Picker.Id
    Start-Sleep -Milliseconds 2000
    if (-not (Set-PickerForeground -Hwnd $p.Hwnd -TimeoutSeconds 5 -ClickInert)) {
        Stop-ProbePicker -Probe $p
        return $null
    }
    return $p
}

try {
    # --- 1. Back is a folder change too ----------------------------------------------------
    Write-Host '--- Up allowed, Back refused ---'
    $active = Start-NavProbe -Arguments @("--folder=$backA", '--deny-nav-after=2') -Tag 'back'
    if ($null -eq $active) {
        $skipped++
    } else {
        $h = $active.Hwnd
        $atOpen = Get-FolderCounts -LogPath $active.LogPath
        [void](Invoke-AltKey -Hwnd $h -Vk 0x26                         )    # Alt+Up
        Start-Sleep -Milliseconds 800
        [void](Wait-Until -TimeoutSeconds 5 -Condition { (Get-FolderCounts -LogPath $active.LogPath).Changed -gt $atOpen.Changed })
        $afterUp = Get-FolderCounts -LogPath $active.LogPath
        [void](Assert-True -Condition ($afterUp.Changed -gt $atOpen.Changed) -Label 'Up was allowed (OnFolderChange)')

        [void](Invoke-AltKey -Hwnd $h -Vk 0x25                         )    # Alt+Left (Back)
        Start-Sleep -Milliseconds 800
        [void](Wait-Until -TimeoutSeconds 5 -Condition { (Get-FolderCounts -LogPath $active.LogPath).Asking -gt $afterUp.Asking })
        $afterBack = Get-FolderCounts -LogPath $active.LogPath
        [void](Assert-True -Condition ($afterBack.Asking -gt $afterUp.Asking) -Label 'Back asked OnFolderChanging')
        [void](Assert-Equal -Actual $afterBack.Changed -Expected $afterUp.Changed -Label 'Back was refused and the view stayed')
        Stop-ProbePicker -Probe $active
        $active = $null
    }

    # --- 2. --deny-nav: the first ask is refused -------------------------------------------
    Write-Host '--- --deny-nav refuses Up ---'
    # (the opening OnFolderChanging is the first; this refuses the Up after it)
    $active = Start-NavProbe -Arguments @("--folder=$gateSub", '--deny-nav-after=1') -Tag 'gate'
    if ($null -eq $active) {
        $skipped++
    } else {
        $atOpen = Get-FolderCounts -LogPath $active.LogPath
        [void](Invoke-AltKey -Hwnd $active.Hwnd -Vk 0x26                        )    # Alt+Up
        Start-Sleep -Milliseconds 800
        [void](Wait-Until -TimeoutSeconds 5 -Condition { (Get-FolderCounts -LogPath $active.LogPath).Asking -gt $atOpen.Asking })
        $after = Get-FolderCounts -LogPath $active.LogPath
        [void](Assert-True -Condition ($after.Asking -gt $atOpen.Asking) -Label '--deny-nav asked OnFolderChanging')
        [void](Assert-Equal -Actual $after.Changed -Expected $atOpen.Changed -Label 'the refused change moved nothing')
        Stop-ProbePicker -Probe $active
        $active = $null
    }

    # --- 3. SetNavigationRoot ---------------------------------------------------------------
    Write-Host '--- navigation root ---'
    $active = Start-NavProbe -Arguments @("--folder=$navInside", "--nav-root=$navRoot") -Tag 'navroot'
    if ($null -eq $active) {
        $skipped++
    } else {
        $atOpen = Get-FolderCounts -LogPath $active.LogPath
        [void](Invoke-AltKey -Hwnd $active.Hwnd -Vk 0x26                        )    # Alt+Up: Inside -> Root
        Start-Sleep -Milliseconds 800
        [void](Wait-Until -TimeoutSeconds 5 -Condition { (Get-FolderCounts -LogPath $active.LogPath).Changed -gt $atOpen.Changed })
        $afterFirst = Get-FolderCounts -LogPath $active.LogPath
        [void](Assert-True -Condition ($afterFirst.Changed -gt $atOpen.Changed) -Label 'Up inside the root moved')

        [void](Invoke-AltKey -Hwnd $active.Hwnd -Vk 0x26                        )    # Alt+Up again: Root -> outside
        Start-Sleep -Milliseconds 800
        $refused = Wait-Until -TimeoutSeconds 5 -Condition {
            (Get-DialogLog -ProcessId $active.Picker.Id).Contains('refused (navigation root')
        }
        $afterSecond = Get-FolderCounts -LogPath $active.LogPath
        [void](Assert-True -Condition ($afterSecond.Changed -eq $afterFirst.Changed) -Label 'Up above the root was refused (the view stayed)')
        [void](Assert-True -Condition $refused -Label 'the picker log says navigation was refused (navigation root)')
        Stop-ProbePicker -Probe $active
        $active = $null
    }

    # --- 4. a tab switch is a folder change -------------------------------------------------
    Write-Host '--- tab switch gate ---'
    $active = Start-NavProbe -Arguments @('--plain', '--save', "--folder=$tabA", '--name=out.txt', '--deny-nav-after=2') -Tag 'tab'
    if ($null -eq $active) {
        $skipped++
    } else {
        $h = $active.Hwnd
        $atOpen = Get-FolderCounts -LogPath $active.LogPath

        # Ctrl+T opens B (new_tab_opens = "folder"); the tab asks, and the app allows the first
        # change.
        [void](Invoke-CtrlKey -Hwnd $h -Vk 0x54                         )    # Ctrl+T
        [void](Wait-Until -TimeoutSeconds 6 -Condition { (Get-FolderCounts -LogPath $active.LogPath).Changed -gt $atOpen.Changed })
        $afterPlus = Get-FolderCounts -LogPath $active.LogPath
        [void](Assert-Equal -Actual $afterPlus.Asking -Expected ($atOpen.Asking + 1) -Label 'the + tab asked')
        [void](Assert-Equal -Actual $afterPlus.Changed -Expected ($atOpen.Changed + 1) -Label 'the + tab moved (one folder change)')

        # Back to the first tab (A): the change asks again and is refused; the dialog stays on B.
        [void](Invoke-CtrlKey -Hwnd $h -Vk 0x09                         )    # Ctrl+Tab (wraps to A)
        Start-Sleep -Milliseconds 600
        [void](Wait-Until -TimeoutSeconds 5 -Condition { (Get-FolderCounts -LogPath $active.LogPath).Asking -gt $afterPlus.Asking })
        $afterBack = Get-FolderCounts -LogPath $active.LogPath
        [void](Assert-Equal -Actual $afterBack.Asking -Expected ($afterPlus.Asking + 1) -Label 'the tab switch asked')
        [void](Assert-Equal -Actual $afterBack.Changed -Expected $afterPlus.Changed -Label 'the tab switch was refused and moved nothing')

        # Save, from the window's bottom-right corner: it must save where the dialog stands, B.
        Invoke-PickerClickCorner -Hwnd $h -Right 237 -Bottom 51 -SettleMs 900
        [void](Wait-Until -TimeoutSeconds 10 -Condition { $active.Probe.HasExited })
        $text = Get-ProbeLog -Path $active.LogPath
        [void](Assert-Result -Text $text -Expected (Join-Path $tabB 'out.txt') -Label 'the save went to B')
        Stop-ProbePicker -Probe $active
        $active = $null
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    if ($active) { Stop-ProbePicker -Probe $active }
    if ($global:SmokeFailures -gt 0) { Show-SmokeDiagnostics -PickerProcessId $lastPickerId -ProbeLogPath $lastNavLog }
    Remove-SmokeWorkspace -Path $workspace
}

if ($global:SmokeFailures -gt 0) { Complete-Smoke -Name $name }
if ($skipped -gt 0) { Skip-Smoke -Name $name -Reason "the desktop did not give the picker the foreground ($skipped phase(s))" }
Complete-Smoke -Name $name
