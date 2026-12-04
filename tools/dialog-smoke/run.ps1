# Runs the dialog smoke suite. One scenario = one Windows PowerShell process, so a hung picker
# or a crashed probe cannot take the runner down with it.
#
#   powershell -NoProfile -File tools\dialog-smoke\run.ps1
#   powershell -NoProfile -File tools\dialog-smoke\run.ps1 -Profile release
#   powershell -NoProfile -File tools\dialog-smoke\run.ps1 -Only keyboard,names
#   powershell -NoProfile -File tools\dialog-smoke\run.ps1 -SkipDesktop
#
# Exit code: 1 when any scenario FAILed, 2 for a bad invocation or a missing build.
param(
    [ValidateSet('fast', 'release')]
    [string]$Profile = 'fast',
    [string]$Only = '',
    [switch]$SkipDesktop,
    [string]$Root = ''
)

$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\common.ps1"

$repoRoot = Get-RepoRoot -Root $Root
$probe = Join-Path $repoRoot "target\$Profile\examples\control_probe.exe"

$allScenarios = @(
    'keyboard',
    'previous-versions',
    'mapped-drive',
    'mouse',
    'mnemonic',
    'names',
    'shortcut',
    'shortcut-options',
    'unc',
    'wsl',
    'long-path',
    'wildcard',
    'hidden',
    'many-files',
    'save-flow',
    'name-history',
    'runtime-updates',
    'create-order',
    'refusals',
    'filter',
    'navigation',
    'multi',
    'phone-multi',
    'phone-options',
    'phone-pin',
    'share',
    'props',
    'fallback',
    'edge-cases'
)
# Pointer input or Alt mnemonics need a real interactive front.
$desktopScenarios = @('mouse', 'mnemonic', 'navigation', 'multi', 'phone-multi', 'phone-options', 'phone-pin', 'wsl', 'hidden', 'wildcard', 'name-history')

if (-not (Test-Path -LiteralPath $probe)) {
    Write-Host "MISSING: $probe"
    if ($Profile -eq 'release') {
        Write-Host 'build it with: cargo build --release -p rf-app --bin rustyfiles'
        Write-Host '              cargo build --release -p rf-dialog --examples'
    } else {
        Write-Host 'build it with: cargo build --profile fast -p rf-app --bin rustyfiles'
        Write-Host '              cargo build --profile fast -p rf-dialog --examples'
    }
    exit 2
}

$selected = @($allScenarios)
if ($Only) {
    $selected = @()
    foreach ($name in $Only.Split(',')) {
        $trimmed = $name.Trim()
        if (-not $trimmed) { continue }
        if ($allScenarios -notcontains $trimmed) {
            Write-Host "unknown scenario '$trimmed'; known: $($allScenarios -join ', ')"
            exit 2
        }
        if ($selected -notcontains $trimmed) { $selected += $trimmed }
    }
    if ($selected.Count -eq 0) {
        Write-Host 'no scenario selected'
        exit 2
    }
}

$powershell = (Get-Command powershell.exe -ErrorAction Stop).Source
$results = @()
$suiteStarted = Get-Date

foreach ($scenario in $selected) {
    Write-Host ''
    Write-Host "===== $scenario ====="
    # A previous aborted scenario may have left its picker or probe behind.
    Stop-SmokeProcesses -TargetDir (Split-Path -Parent $probe)

    if ($SkipDesktop -and ($desktopScenarios -contains $scenario)) {
        Write-Host "SKIP: -SkipDesktop (needs pointer input or Alt mnemonics)"
        $results += [pscustomobject]@{ Name = $scenario; Verdict = 'SKIP'; Exit = 0; Seconds = 0.0 }
        continue
    }

    $scriptPath = Join-Path $PSScriptRoot "$scenario.ps1"
    if (-not (Test-Path -LiteralPath $scriptPath)) {
        Write-Host "MISSING: $scriptPath"
        $results += [pscustomobject]@{ Name = $scenario; Verdict = 'FAIL'; Exit = 1; Seconds = 0.0 }
        continue
    }

    $started = Get-Date
    $raw = & $powershell -NoProfile -File $scriptPath -Profile $Profile -Root $repoRoot 2>&1
    $exitCode = $LASTEXITCODE
    $lines = @($raw | ForEach-Object {
        if ($_ -is [System.Management.Automation.ErrorRecord]) { $_.ToString() } else { [string]$_ }
    })
    foreach ($line in $lines) { Write-Host $line }

    $finalLine = @($lines | Where-Object { $_ -match 'smoke:\s+(PASS|FAIL|SKIP)\s*$' } | Select-Object -Last 1)
    $verdict = 'FAIL'
    if ($exitCode -eq 0 -and $finalLine -match 'PASS') { $verdict = 'PASS' }
    elseif ($exitCode -eq 0 -and $finalLine -match 'SKIP') { $verdict = 'SKIP' }

    $seconds = [math]::Round(((Get-Date) - $started).TotalSeconds, 1)
    $results += [pscustomobject]@{ Name = $scenario; Verdict = $verdict; Exit = $exitCode; Seconds = $seconds }
    # A scenario that failed in the middle may not have reached its finally: do not let its
    # window hold the next dialog.
    Stop-SmokeProcesses -TargetDir (Split-Path -Parent $probe)
}

$elapsed = [math]::Round(((Get-Date) - $suiteStarted).TotalSeconds, 1)
$passed = @($results | Where-Object { $_.Verdict -eq 'PASS' }).Count
$failed = @($results | Where-Object { $_.Verdict -eq 'FAIL' }).Count
$skipped = @($results | Where-Object { $_.Verdict -eq 'SKIP' }).Count

Write-Host ''
Write-Host '===== summary ====='
foreach ($result in $results) {
    Write-Host ('{0,-18} {1,-5} {2,6:N1}s' -f $result.Name, $result.Verdict, $result.Seconds)
}
Write-Host ('PASS {0}  FAIL {1}  SKIP {2}  ({3:N1}s)' -f $passed, $failed, $skipped, $elapsed)

if ($failed -gt 0) { exit 1 }
exit 0
