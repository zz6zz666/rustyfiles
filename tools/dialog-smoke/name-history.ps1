# The name box's drop-down: Windows' filename combo history (`OpenSavePidlMRU`). A seeded test
# key stands in for the user's real history, the picker reads it for the dialog's file type, the
# arrow opens the list, and choosing an entry puts its path in the name box.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'name-history'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null
$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null
$probe = $null
$regRoot = $null

# A stored history value is a shell PIDL, not a path; make one the way the shell does.
if (-not ('RfMruPidl' -as [type])) {
    Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class RfMruPidl {
    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    private static extern int SHParseDisplayName(string name, IntPtr bindCtx, out IntPtr pidl, uint sfgaoIn, IntPtr sfgaoOut);
    [DllImport("ole32.dll")]
    private static extern void CoTaskMemFree(IntPtr p);
    public static byte[] Bytes(string path) {
        IntPtr pidl;
        if (SHParseDisplayName(path, IntPtr.Zero, out pidl, 0, IntPtr.Zero) != 0) return null;
        try {
            int len = 0;
            while (true) {
                short cb = Marshal.ReadInt16(pidl, len);
                if (cb == 0) { len += 2; break; }
                len += cb;
            }
            byte[] bytes = new byte[len];
            Marshal.Copy(pidl, bytes, 0, len);
            return bytes;
        } finally { CoTaskMemFree(pidl); }
    }
}
"@
}

try {
    $ext = 'rfsmru' + ([guid]::NewGuid().ToString('N').Substring(0, 4))
    $files = Join-Path $workspace 'files'
    New-Item -ItemType Directory -Path $files -Force | Out-Null
    $seed = Join-Path $files "seeded.$ext"
    Set-Content -LiteralPath $seed -Value 'seed' -NoNewline

    # The picker's history root is pointed at a test key, so the user's real lists stay untouched.
    $regRoot = 'Software\rustyfiles-tests\name-history-' + [guid]::NewGuid().ToString('N')
    $regKey = "HKCU:\$regRoot\$ext"
    New-Item -Path $regKey -Force | Out-Null
    $bytes = [RfMruPidl]::Bytes($seed)
    if (-not $bytes) { throw "could not make a PIDL for $seed" }
    New-ItemProperty -Path $regKey -Name '0' -PropertyType Binary -Value $bytes -Force | Out-Null
    $order = [byte[]](0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF)
    New-ItemProperty -Path $regKey -Name 'MRUListEx' -PropertyType Binary -Value $order -Force | Out-Null
    $env:RUSTYFILES_MRU_ROOT = $regRoot

    $probe = Start-ProbePicker -Arguments @('--save', "--type-ext=$ext", "--folder=$files") -Tag 'name-history'
    if (-not $probe.Found) {
        Add-SmokeFailure 'no picker for the name-history case'
    } else {
        Start-Sleep -Milliseconds 2000
        # The arrow at the name box's right edge (the same corner in every picker layout).
        Invoke-PickerClickCorner -Hwnd $probe.Hwnd -Right 61 -Bottom 98 -SettleMs 600
        $popup = Wait-SecondaryWindow -Primary $probe.Hwnd -ProcessId $probe.Picker.Id -TimeoutSeconds 5
        if ($popup -eq [IntPtr]::Zero) {
            Add-SmokeFailure 'the name box did not open its history list'
        } else {
            # One seeded entry: Down reaches it, Enter chooses it.
            Invoke-PickerKey -Hwnd $popup -Vk 0x28
            Invoke-PickerKey -Hwnd $popup -Vk 0x0D
            [void](Wait-Until -TimeoutSeconds 5 -Condition { -not [RfSmoke]::IsWindow($popup) })
            $log = Get-DialogLog -ProcessId $probe.Picker.Id
            [void](Assert-Contains -Text $log -Needle "name history chose $seed" -Label 'the chosen history entry is the seeded path')

            # The keyboard opens the same list: focus the name box, Alt+Down, then Esc closes it.
            Invoke-PickerClickRaw -Hwnd $probe.Hwnd -X 300 -Y 620 -SettleMs 300
            [void](Invoke-AltKey -Hwnd $probe.Hwnd -Vk 0x28)
            $keyboardPopup = Wait-SecondaryWindow -Primary $probe.Hwnd -ProcessId $probe.Picker.Id -TimeoutSeconds 5
            if ($keyboardPopup -eq [IntPtr]::Zero) {
                Add-SmokeFailure 'Alt+Down did not open the name box history'
            } else {
                Invoke-PickerKey -Hwnd $keyboardPopup -Vk 0x1B
                [void](Wait-Until -TimeoutSeconds 3 -Condition { -not [RfSmoke]::IsWindow($keyboardPopup) })
            }
        }
        # The answered name goes back to Windows' lists. The seeded file is removed first, so
        # this is also a Save name that does not exist yet (Windows stores those too).
        Remove-Item -LiteralPath $seed -Force -ErrorAction SilentlyContinue
        Invoke-PickerKey -Hwnd $probe.Hwnd -Vk 0x0D
        [void](Wait-Until -TimeoutSeconds 5 -Condition { $probe.Probe.HasExited })
        if (-not $probe.Probe.HasExited) {
            Add-SmokeFailure 'the Save dialog did not answer the chosen history name'
        } else {
            $answeredExt = Get-Item -LiteralPath "HKCU:\$regRoot\$ext" -ErrorAction SilentlyContinue
            $answeredAll = Get-Item -LiteralPath "HKCU:\$regRoot\*" -ErrorAction SilentlyContinue
            if (-not $answeredExt) { Add-SmokeFailure 'the answered name was not written to the file type list' }
            if (-not $answeredAll) { Add-SmokeFailure 'the answered name was not written to the all-files list' }
            foreach ($entry in @($answeredExt, $answeredAll)) {
                if ($entry) {
                    $orderBack = (Get-ItemProperty -LiteralPath $entry.PSPath -Name 'MRUListEx' -ErrorAction SilentlyContinue).MRUListEx
                    if (-not $orderBack -or $orderBack.Length -lt 8) {
                        Add-SmokeFailure "a written MRU list has no entry ($($entry.PSPath))"
                    }
                }
            }
        }
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    if ($probe) { Stop-ProbePicker -Probe $probe }
    Remove-Item Env:RUSTYFILES_MRU_ROOT -ErrorAction SilentlyContinue
    if ($regRoot) { Remove-Item -LiteralPath "HKCU:\$regRoot" -Recurse -Force -ErrorAction SilentlyContinue }
    if ($global:SmokeFailures -gt 0) {
        Show-SmokeDiagnostics -PickerProcessId $(if ($probe -and $probe.Picker) { $probe.Picker.Id } else { 0 }) -ProbeLogPath $(if ($probe) { $probe.LogPath } else { '' })
    }
    Remove-SmokeWorkspace -Path $workspace
}

Complete-Smoke -Name $name
