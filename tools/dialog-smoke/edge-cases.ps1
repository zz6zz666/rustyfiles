# The cases around one dialog: two dialogs at once (each answers its own app) and a host that
# goes away while its dialog is on screen (the picker closes with it). Keys are posted to each
# window, so the two never compete for the pointer or the front; no interactive desktop needed.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'edge-cases'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null
$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null

$dirA = Join-Path $workspace 'A'
$dirB = Join-Path $workspace 'B'
New-Item -ItemType Directory -Path $dirA, $dirB -Force | Out-Null

$probes = @()
$pickers = @()
$log1 = ''
$log2 = ''
$log3 = ''

# New rustyfiles processes (under target\<Profile>) that were not running before, with a main
# window, up to $Count of them.
function Wait-NewPickers {
    param([int[]]$BeforeIds, [int]$Count, [int]$TimeoutSeconds = 20)
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ((Get-Date) -lt $deadline) {
        $found = @()
        foreach ($candidate in Get-PickerProcesses) {
            if ($BeforeIds -contains $candidate.Id) { continue }
            try { $candidate.Refresh() } catch { continue }
            if (-not $candidate.HasExited -and $candidate.MainWindowHandle -ne [IntPtr]::Zero) {
                $found += $candidate
            }
        }
        if ($found.Count -ge $Count) { return @($found | Select-Object -First $Count) }
        Start-Sleep -Milliseconds 250
    }
    return @()
}

function Stop-EdgeProcesses {
    param([object[]]$PickerList, [object[]]$ProbeList)
    foreach ($picker in $PickerList) {
        if ($null -ne $picker) { try { if (-not $picker.HasExited) { Stop-Process -Id $picker.Id -Force -ErrorAction SilentlyContinue } } catch { } }
    }
    foreach ($probe in $ProbeList) {
        if ($null -ne $probe) { try { if (-not $probe.HasExited) { Stop-Process -Id $probe.Id -Force -ErrorAction SilentlyContinue } } catch { } }
    }
}

try {
    # --- 1. two dialogs at once ------------------------------------------------------------
    Write-Host '--- two dialogs at once ---'
    $beforeIds = Get-PickerIds
    $log1 = Join-Path $workspace 'edge-one.log'
    $log2 = Join-Path $workspace 'edge-two.log'
    $p1 = Start-Process -FilePath $global:SmokeExe -ArgumentList (Join-ProcessArguments -Arguments @('--plain', '--save', "--folder=$dirA", '--name=one.txt')) -PassThru -RedirectStandardOutput $log1
    $p2 = Start-Process -FilePath $global:SmokeExe -ArgumentList (Join-ProcessArguments -Arguments @('--plain', '--save', "--folder=$dirB", '--name=two.txt')) -PassThru -RedirectStandardOutput $log2
    $probes = @($p1, $p2)

    $pickers = @(Wait-NewPickers -BeforeIds $beforeIds -Count 2 -TimeoutSeconds 20)
    if ($pickers.Count -ne 2) {
        Add-SmokeFailure "two dialogs are on screen at once (found $($pickers.Count), not 2)"
    } else {
        Write-Host 'ok: two dialogs are on screen at once'
        # (a Save dialog opens with the keyboard in its name box: Enter answers each one. Keys
        # are posted to the window itself.)
        Start-Sleep -Milliseconds 1500
        foreach ($picker in $pickers) {
            $h = $picker.MainWindowHandle
            Invoke-PickerEnter -Hwnd $h
            try { $picker.Refresh() } catch { }
            if (-not $picker.HasExited) { Invoke-PickerEnter -Hwnd $h }
        }
        [void](Wait-Until -TimeoutSeconds 12 -Condition { $p1.HasExited -and $p2.HasExited })
        Start-Sleep -Milliseconds 500
        $text1 = Get-ProbeLog -Path $log1
        $text2 = Get-ProbeLog -Path $log2
        [void](Assert-Result -Text $text1 -Expected (Join-Path $dirA 'one.txt') -Label 'the first app got its answer')
        [void](Assert-Result -Text $text2 -Expected (Join-Path $dirB 'two.txt') -Label 'the second app got its answer')
    }
    Stop-EdgeProcesses -PickerList $pickers -ProbeList $probes
    $probes = @()
    $pickers = @()
    Start-Sleep -Milliseconds 500

    # --- 2. the host goes away while the dialog is up --------------------------------------
    Write-Host '--- the host goes away while the dialog is up ---'
    $beforeIds = Get-PickerIds
    $log3 = Join-Path $workspace 'edge-gone.log'
    $p3 = Start-Process -FilePath $global:SmokeExe -ArgumentList (Join-ProcessArguments -Arguments @('--plain', '--save', "--folder=$dirA", '--name=gone.txt')) -PassThru -RedirectStandardOutput $log3
    $probes = @($p3)
    $picker3 = @(Wait-NewPickers -BeforeIds $beforeIds -Count 1 -TimeoutSeconds 20)
    $pickers = @($picker3)
    if ($picker3.Count -eq 0) {
        Add-SmokeFailure 'no dialog for the host-exit case'
    } else {
        Write-Host 'ok: the dialog is up while its host runs'
        $picker = $picker3[0]
        Stop-Process -Id $p3.Id -Force
        $exited = Wait-Until -TimeoutSeconds 10 -Condition {
            try { $picker.Refresh() } catch { }
            $picker.HasExited
        }
        if ($exited) {
            Write-Host 'ok: the dialog closed when its host went away'
        } else {
            Add-SmokeFailure 'the dialog outlived its host (still running)'
        }
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    if ($pickers.Count -gt 0 -or $probes.Count -gt 0) { Stop-EdgeProcesses -PickerList $pickers -ProbeList $probes }
    if ($global:SmokeFailures -gt 0) {
        foreach ($path in @($log1, $log2, $log3)) {
            if ($path) { Show-SmokeDiagnostics -ProbeLogPath $path }
        }
    }
    Remove-SmokeWorkspace -Path $workspace
}

Complete-Smoke -Name $name
