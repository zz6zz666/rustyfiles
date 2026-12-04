# A WSL distribution's files through its UNC namespace (`\\wsl.localhost\<distro>\...`): the
# picker treats it as an ordinary UNC file-system path, with no special case. Opens a file and
# answers it by its UNC path, then saves a name there and answers that path. SKIP when WSL or a
# distribution is not installed/reachable on this machine.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'wsl'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null

$distro = ((wsl.exe -l -q 2>$null) -replace "`0", '') -split "`r?`n" | Where-Object { $_.Trim() } | Select-Object -First 1
if (-not $distro) {
    Skip-Smoke -Name $name -Reason 'no WSL distribution is installed'
}
$distro = $distro.Trim()
$share = "\\wsl.localhost\$distro"
if (-not (Test-Path -LiteralPath $share)) {
    Skip-Smoke -Name $name -Reason "WSL path $share is not reachable"
}

$workspace = New-SmokeWorkspace -Name $name
$root = Join-Path $share ("tmp\rf-wsl-smoke-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
$dir = Join-Path $root 'files'
$saveName = 'rf-wsl-save.txt'
$probe = $null
try {
    New-Item -ItemType Directory -Path $dir -Force | Out-Null
    Set-Content -LiteralPath (Join-Path $dir 'sample.txt') -Value 'wsl' -NoNewline
    New-Item -ItemType Directory -Path (Join-Path $dir 'older') -Force | Out-Null
    New-IsolatedConfig -Workspace $workspace | Out-Null

    Write-Host '--- Open a WSL file by its UNC path ---'
    $probe = Start-ProbePicker -Arguments @('--plain', '--probe-folder', '--name=sample.txt', "--folder=$dir") -Tag 'wsl-open'
    if (-not $probe.Found) {
        Add-SmokeFailure 'the picker window did not appear for the WSL folder'
    } else {
        Start-Sleep -Milliseconds 1500
        $h = $probe.Hwnd
        Invoke-PickerKey -Hwnd $h -Vk 0x28        # Down: sample.txt
        Start-Sleep -Milliseconds 300
        Invoke-PickerKey -Hwnd $h -Vk 0x09        # list -> name box
        Invoke-PickerKey -Hwnd $h -Vk 0x09        # name -> Open
        Invoke-PickerKey -Hwnd $h -Vk 0x0D
        [void](Wait-Until -TimeoutSeconds 20 -Condition { $probe.Probe.HasExited })
        $text = Get-ProbeLog -Path $probe.LogPath
        [void](Assert-Contains -Text $text -Needle 'Show -> Ok' -Label 'the WSL file dialog answered')
        [void](Assert-Contains -Text $text -Needle $dir -Label 'the answer keeps the WSL UNC folder')
        [void](Assert-Contains -Text $text -Needle 'sample.txt' -Label 'the answer is the selected WSL file')
        Stop-ProbePicker -Probe $probe
        $probe = $null
    }

    Write-Host '--- Save into a WSL folder ---'
    $probe = Start-ProbePicker -Arguments @('--plain', '--save', "--folder=$dir", "--name=$saveName") -Tag 'wsl-save'
    if (-not $probe.Found) {
        Add-SmokeFailure 'the picker window did not appear for the WSL Save'
    } else {
        Start-Sleep -Milliseconds 1500
        [void](Set-PickerForeground -Hwnd $probe.Hwnd -TimeoutSeconds 5 -ClickInert)
        Invoke-PickerClickCorner -Hwnd $probe.Hwnd -Right 192 -Bottom 42 -SettleMs 900
        [void](Wait-Until -TimeoutSeconds 20 -Condition { $probe.Probe.HasExited })
        $text = Get-ProbeLog -Path $probe.LogPath
        [void](Assert-Contains -Text $text -Needle 'Show -> Ok' -Label 'the WSL Save answered')
        [void](Assert-Contains -Text $text -Needle (Join-Path $dir $saveName) -Label 'the Save answer keeps the WSL UNC folder')
        Stop-ProbePicker -Probe $probe
        $probe = $null
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    if ($probe) { Stop-ProbePicker -Probe $probe }
    Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
    Remove-SmokeWorkspace -Path $workspace
}

if ($global:SmokeFailures -gt 0) { Complete-Smoke -Name $name }
Complete-Smoke -Name $name
