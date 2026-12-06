# A mapped network drive: "Show previous versions" for `Z:\…` must use the share's UNC path
# and be not-local, as it is for a UNC path typed directly (the query carries IsLocal:000b=0).
# The scenario maps the machine's own C$ administrative share under a free drive letter and
# removes it in finally. SKIP when the mapping cannot be made (loopback SMB is often blocked).
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'mapped-drive'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null

$workspace = New-SmokeWorkspace -Name $name
$dir = Join-Path $workspace 'files'
New-Item -ItemType Directory -Path $dir -Force | Out-Null
Set-Content -LiteralPath (Join-Path $dir 'sample.txt') -Value 'x' -NoNewline
New-IsolatedConfig -Workspace $workspace | Out-Null

if (-not $dir.StartsWith('C:\', [StringComparison]::OrdinalIgnoreCase)) {
    Skip-Smoke -Name $name -Reason 'the temp workspace is not on C:'
}
$letter = @('Z', 'Y', 'X', 'W', 'V', 'U') | Where-Object { -not (Test-Path -LiteralPath "${_}:\") } | Select-Object -First 1
if (-not $letter) {
    Skip-Smoke -Name $name -Reason 'no free drive letter'
}
$share = "\\$([System.Net.Dns]::GetHostName())\C$"
$mapped = $false
$probe = $null
try {
    $out = & cmd.exe /c "net use ${letter}: `"$share`" /persistent:no" 2>&1
    $mapped = ($LASTEXITCODE -eq 0 -and (Test-Path -LiteralPath "${letter}:\"))
    if (-not $mapped) {
        Skip-Smoke -Name $name -Reason "the C`$ share could not be mapped: $($out -join ' ')"
    }
    $mappedDir = "${letter}:\" + $dir.Substring(3)
    if (-not (Test-Path -LiteralPath (Join-Path $mappedDir 'sample.txt'))) {
        Skip-Smoke -Name $name -Reason 'the mapped folder is not reachable'
    }

    $probe = Start-ProbePicker -Arguments @('--only=drop', '--probe-folder', '--name=sample.txt', "--folder=$mappedDir") -Tag 'mapped-drive'
    if (-not $probe.Found) {
        Add-SmokeFailure 'the picker window did not appear for a mapped drive'
    } else {
        Start-Sleep -Milliseconds 1500
        $h = $probe.Hwnd
        Invoke-PickerKey -Hwnd $h -Vk 0x28        # Down: select sample.txt
        Start-Sleep -Milliseconds 300
        Invoke-PickerKey -Hwnd $h -Vk 0x09        # list -> name box
        Invoke-PickerKey -Hwnd $h -Vk 0x09        # name -> split button
        Invoke-PickerKey -Hwnd $h -Vk 0x28        # Down: open the list
        $popup = Wait-SecondaryWindow -Primary $h -ProcessId $probe.Picker.Id -TimeoutSeconds 8
        if ($popup -eq [IntPtr]::Zero) {
            Add-SmokeFailure 'the split Open button did not open its list over a mapped drive'
        } else {
            Start-Sleep -Milliseconds 400
            Invoke-PickerKey -Hwnd $popup -Vk 0x28    # Drop B
            Invoke-PickerKey -Hwnd $popup -Vk 0x28    # Show previous versions
            Invoke-PickerKey -Hwnd $popup -Vk 0x0D    # Enter
            [void](Wait-Until -TimeoutSeconds 3 -Condition { -not [RfSmoke]::IsWindow($popup) })
        }
        $reached = Wait-Until -TimeoutSeconds 10 -Condition {
            (Get-ProbeLog -Path $probe.LogPath) -match 'A3C3D402-E56C-4033-95F7-4885E80B0111.*IsLocal:000b=0&'
        }
        $text = Get-ProbeLog -Path $probe.LogPath
        [void](Assert-True -Condition $reached -Label 'a mapped drive navigates with IsLocal=0')
        [void](Assert-Match -Text $text -Regex 'A3C3D402-E56C-4033-95F7-4885E80B0111.*UNC=%5C%5C[^&%]+%5CC\$%5C' -Label 'the query uses the share UNC path, not the drive letter')
        [void](Assert-True -Condition (-not $probe.Probe.HasExited) -Label 'the mapped-drive dialog stays open')
        Stop-ProbePicker -Probe $probe
        $probe = $null
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    if ($probe) { Stop-ProbePicker -Probe $probe }
    if ($mapped) { & cmd.exe /c "net use ${letter}: /delete /y" 2>&1 | Out-Null }
    Remove-SmokeWorkspace -Path $workspace
}

if ($global:SmokeFailures -gt 0) { Complete-Smoke -Name $name }
Complete-Smoke -Name $name
