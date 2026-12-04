# The wrapper's fallback: when rustyfiles cannot be started (the probe run from a folder with no
# picker beside it) or the user chose Windows' dialog (RUSTYFILES_DIALOG_OFF), Show must put
# Windows' own #32770 dialog on screen; closing it answers ERROR_CANCELLED. A picker killed
# while its dialog is open is the same: the DLL falls back.
#
# No pointer input: the native dialog is found by class and closed with WM_CLOSE. The DLL's
# lines in dialog.log carry the probe PID.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'fallback'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null
$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null

$fallbackDir = Join-Path $workspace 'fallback'
New-Item -ItemType Directory -Path $fallbackDir -Force | Out-Null
$probeCopy = Join-Path $fallbackDir 'control_probe.exe'
Copy-Item -LiteralPath $global:SmokeExe -Destination $probeCopy -Force
# The wrapper looks for target\<Profile>\rustyfiles.exe two levels above this copy; make sure
# nothing of that name sits beside it.
Remove-Item -LiteralPath (Join-Path $fallbackDir 'rustyfiles.exe') -ErrorAction SilentlyContinue

$activeProcess = $null

function Close-NativeDialog {
    param([IntPtr]$Hwnd, $Process)
    Start-Sleep -Milliseconds 400
    [RfSmoke]::PostMessageW($Hwnd, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null    # WM_CLOSE
    $exited = Wait-Until -TimeoutSeconds 8 -Condition { $Process.HasExited }
    if (-not $exited) {
        try { Stop-Process -Id $Process.Id -Force -ErrorAction SilentlyContinue } catch { }
    }
    return $exited
}

# One fallback case: no picker beside the copied probe, or RUSTYFILES_DIALOG_OFF.
function Invoke-FallbackCase {
    param([string]$CaseName, [bool]$DialogOff)

    if ($DialogOff) { $env:RUSTYFILES_DIALOG_OFF = '1' }
    else { Remove-Item Env:RUSTYFILES_DIALOG_OFF -ErrorAction SilentlyContinue }
    $beforeIds = Get-PickerIds

    $out = Join-Path $workspace "fallback-$CaseName.log"
    Remove-Item -LiteralPath $out -ErrorAction SilentlyContinue
    $process = Start-Process -FilePath $probeCopy -PassThru -RedirectStandardOutput $out
    $script:activeProcess = $process
    try {
        $h = Wait-NativeDialog -ProcessId $process.Id -TimeoutSeconds 15
        if ($h -eq [IntPtr]::Zero) {
            Add-SmokeFailure "$CaseName : no dialog window"
            return
        }
        $exited = Close-NativeDialog -Hwnd $h -Process $process
        $text = Get-ProbeLog -Path $out
        [void](Assert-True -Condition $exited -Label "$CaseName : the native dialog closed")
        [void](Assert-Contains -Text $text -Needle 'Show -> Error { code: HRESULT(0x800704C7)' -Label "$CaseName : Windows' dialog answered (cancelled)")
        $folderEvents = ([regex]::Matches($text, '(?m)^event OnFolderChange')).Count
        [void](Assert-Equal -Actual $folderEvents -Expected 1 -Label "$CaseName : the app hears one opening folder change, not two")

        $want = if ($DialogOff) { 'RUSTYFILES_DIALOG_OFF' } else { 'no answer from rustyfiles' }
        $dllLog = Get-DialogLog -ProcessId $process.Id
        [void](Assert-Contains -Text $dllLog -Needle $want -Label "$CaseName : the DLL log says $want")

        if (-not $DialogOff) {
            $newPickers = @(Get-PickerIds | Where-Object { $beforeIds -notcontains $_ })
            [void](Assert-Equal -Actual $newPickers.Count -Expected 0 -Label "$CaseName : no picker was started")
        }
    } finally {
        if (-not $process.HasExited) { try { Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue } catch { } }
        $script:activeProcess = $null
        Remove-Item Env:RUSTYFILES_DIALOG_OFF -ErrorAction SilentlyContinue
    }
}

try {
    Write-Host '--- no picker beside the probe: falls back to Windows'' dialog ---'
    Invoke-FallbackCase -CaseName 'no-picker' -DialogOff $false

    Write-Host '--- RUSTYFILES_DIALOG_OFF: Windows'' dialog without asking ---'
    Invoke-FallbackCase -CaseName 'dialog-off' -DialogOff $true

    Write-Host '--- the picker is killed while its dialog is open: falls back ---'
    $beforeIds = Get-PickerIds
    $out = Join-Path $workspace 'fallback-crash.log'
    Remove-Item -LiteralPath $out -ErrorAction SilentlyContinue
    $probe = Start-Process -FilePath $global:SmokeExe -PassThru -RedirectStandardOutput $out
    $script:activeProcess = $probe
    try {
        $picker = $null
        $deadline = (Get-Date).AddSeconds(20)
        while ((Get-Date) -lt $deadline) {
            foreach ($candidate in Get-PickerProcesses) {
                if ($beforeIds -contains $candidate.Id) { continue }
                try { $candidate.Refresh() } catch { continue }
                if (-not $candidate.HasExited -and $candidate.MainWindowHandle -ne [IntPtr]::Zero) {
                    $picker = $candidate
                    break
                }
            }
            if ($picker) { break }
            if ($probe.HasExited) { break }
            Start-Sleep -Milliseconds 200
        }

        if ($null -eq $picker) {
            Add-SmokeFailure 'crash : the picker never started'
        } else {
            Start-Sleep -Milliseconds 2500
            try { Stop-Process -Id $picker.Id -Force -ErrorAction SilentlyContinue } catch { }
            $h = Wait-NativeDialog -ProcessId $probe.Id -TimeoutSeconds 20
            if ($h -eq [IntPtr]::Zero) {
                Add-SmokeFailure "crash : Windows' dialog did not take over"
            } else {
                [void](Close-NativeDialog -Hwnd $h -Process $probe)
                $text = Get-ProbeLog -Path $out
                [void](Assert-Contains -Text $text -Needle 'Show -> Error { code: HRESULT(0x800704C7)' -Label 'crash : Windows'' dialog answered (cancelled)')
                $folderEvents = ([regex]::Matches($text, '(?m)^event OnFolderChange')).Count
                [void](Assert-Equal -Actual $folderEvents -Expected 1 -Label 'crash : the app hears one opening folder change, not two')
                $dllLog = Get-DialogLog -ProcessId $probe.Id
                [void](Assert-Contains -Text $dllLog -Needle 'no answer from rustyfiles' -Label 'crash : the DLL fell back (no answer from rustyfiles)')
            }
        }
    } finally {
        if ($null -ne $picker) { try { if (-not $picker.HasExited) { Stop-Process -Id $picker.Id -Force -ErrorAction SilentlyContinue } } catch { } }
        if (-not $probe.HasExited) { try { Stop-Process -Id $probe.Id -Force -ErrorAction SilentlyContinue } catch { } }
        $script:activeProcess = $null
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    if ($script:activeProcess) { try { Stop-Process -Id $script:activeProcess.Id -Force -ErrorAction SilentlyContinue } catch { } }
    Remove-Item Env:RUSTYFILES_DIALOG_OFF -ErrorAction SilentlyContinue
    if ($global:SmokeFailures -gt 0) { Show-SmokeDiagnostics -Probe $null -PickerProcessId 0 }
    Remove-SmokeWorkspace -Path $workspace
}

Complete-Smoke -Name $name
