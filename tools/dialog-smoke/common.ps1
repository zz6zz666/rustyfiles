# Shared P/Invoke declarations, process/window plumbing, logging and assertions for the
# rustyfiles dialog smoke suite. Every scenario dot-sources this file and calls Initialize-Smoke
# first. Nothing here changes IFEO or the ExecutionPolicy; the only environment variables touched
# are the picker's own test switches (RUSTYFILES_CONFIG_DIR, RUSTYFILES_MULTI_INSTANCE,
# RUSTYFILES_MRU_ROOT in the name-history scenario, and RUSTYFILES_DIALOG_OFF in the fallback
# scenario). The name-history scenario writes only its own temporary HKCU test key and removes it.
$ErrorActionPreference = 'Continue'

$script:SmokeDir = $PSScriptRoot

if (-not ('RfSmoke' -as [type])) {
Add-Type @"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

public class RfSmoke {
    public delegate bool EnumProc(IntPtr h, IntPtr l);

    [StructLayout(LayoutKind.Sequential)]
    public struct RECT { public int Left, Top, Right, Bottom; }

    [StructLayout(LayoutKind.Sequential)]
    public struct POINT { public int X, Y; }

    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool GetCursorPos(out POINT p);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint dx, uint dy, uint data, UIntPtr extra);
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint msg, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern uint MapVirtualKeyW(uint code, uint map);
    [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint attach, uint attachTo, bool on);
    [DllImport("user32.dll")] public static extern bool SetKeyboardState(byte[] state);
    [DllImport("user32.dll")] public static extern bool GetKeyboardState(byte[] state);
    [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
    [DllImport("user32.dll")] public static extern bool BringWindowToTop(IntPtr h);
    [DllImport("user32.dll")] public static extern int GetWindowLongW(IntPtr h, int index);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassNameW(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr h, StringBuilder s, int n);
    [DllImport("kernel32.dll")] public static extern uint GetLastError();
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();

    /// Every visible top-level window of one process.
    public static IntPtr[] Windows(uint pid) {
        var list = new List<IntPtr>();
        EnumWindows((h, l) => {
            uint p; GetWindowThreadProcessId(h, out p);
            if (p == pid && IsWindowVisible(h)) list.Add(h);
            return true;
        }, IntPtr.Zero);
        return list.ToArray();
    }

    /// The largest visible #32770 (Windows' own dialog class) of one process.
    public static IntPtr Dialog(uint pid) {
        IntPtr best = IntPtr.Zero; long area = 0;
        EnumWindows((h, l) => {
            uint p; GetWindowThreadProcessId(h, out p);
            if (p == pid && IsWindowVisible(h)) {
                var cls = new StringBuilder(64); GetClassNameW(h, cls, 64);
                if (cls.ToString() != "#32770") return true;
                RECT r; GetWindowRect(h, out r);
                long a = (long)(r.Right - r.Left) * (r.Bottom - r.Top);
                if (a > area) { area = a; best = h; }
            }
            return true;
        }, IntPtr.Zero);
        return best;
    }

    /// The largest visible top-level window of one process.
    public static IntPtr Largest(uint pid) {
        IntPtr best = IntPtr.Zero; long area = 0;
        EnumWindows((h, l) => {
            uint p; GetWindowThreadProcessId(h, out p);
            if (p == pid && IsWindowVisible(h)) {
                RECT r; GetWindowRect(h, out r);
                long a = (long)(r.Right - r.Left) * (r.Bottom - r.Top);
                if (a > area) { area = a; best = h; }
            }
            return true;
        }, IntPtr.Zero);
        return best;
    }
}
"@
}

# ---------------------------------------------------------------------------------------------
# Repository, environment and workspaces
# ---------------------------------------------------------------------------------------------

function Get-RepoRoot {
    param([string]$Root)
    if ($Root) { return (Resolve-Path -LiteralPath $Root).Path }
    # tools\dialog-smoke -> tools -> the checkout
    $candidate = Split-Path (Split-Path $script:SmokeDir -Parent) -Parent
    return (Resolve-Path -LiteralPath $candidate).Path
}

function Initialize-Smoke {
    param([string]$Profile = 'fast', [string]$Root = '')

    if ($Profile -notin @('fast', 'release')) { throw "profile must be 'fast' or 'release', not '$Profile'" }

    $global:SmokeRoot = Get-RepoRoot -Root $Root
    $global:SmokeProfile = $Profile
    $global:SmokeExe = Join-Path $global:SmokeRoot "target\$Profile\examples\control_probe.exe"
    $global:SmokePickerDir = Join-Path $global:SmokeRoot "target\$Profile"
    $global:SmokeFailures = 0
    $global:SmokeWorkspaces = New-Object 'System.Collections.Generic.List[string]'

    [RfSmoke]::SetProcessDPIAware() | Out-Null
    # The test copy must not hand the pick request to a rustyfiles the user is already running.
    $env:RUSTYFILES_MULTI_INSTANCE = '1'
    # A picker answers a file by adding it to Windows' name history; keep every scenario's
    # history in a key of its own, removed when the scenario ends (never the user's list).
    $global:SmokeMruRoot = 'Software\rustyfiles-tests\smoke-' + [guid]::NewGuid().ToString('N')
    $env:RUSTYFILES_MRU_ROOT = $global:SmokeMruRoot
    # A stale value from the caller's shell would turn every dialog into Windows' own.
    Remove-Item Env:RUSTYFILES_DIALOG_OFF -ErrorAction SilentlyContinue

    if (-not (Test-Path -LiteralPath $global:SmokeExe)) {
        Write-Host "MISSING: $($global:SmokeExe)"
        if ($Profile -eq 'release') {
            Write-Host 'build it with: cargo build --release -p rf-app --bin rustyfiles'
            Write-Host '              cargo build --release -p rf-dialog --examples'
        } else {
            Write-Host 'build it with: cargo build --profile fast -p rf-app --bin rustyfiles'
            Write-Host '              cargo build --profile fast -p rf-dialog --examples'
        }
        exit 2
    }

    return [pscustomobject]@{
        Root       = $global:SmokeRoot
        Profile    = $Profile
        Exe        = $global:SmokeExe
        PickerDir  = $global:SmokePickerDir
    }
}

function New-SmokeWorkspace {
    param([string]$Name = 'smoke')
    $safe = ($Name -replace '[^A-Za-z0-9_.-]', '_')
    $path = Join-Path $env:TEMP ('rf-smoke-{0}-{1}' -f $safe, [guid]::NewGuid().ToString('N').Substring(0, 8))
    New-Item -ItemType Directory -Path $path -Force | Out-Null
    $global:SmokeWorkspaces.Add($path)
    return $path
}

function New-IsolatedConfig {
    param(
        [string]$Workspace,
        [string[]]$ExtraSettings = @()
    )
    if ($Workspace) {
        $cfg = Join-Path $Workspace 'config'
    } else {
        $cfg = Join-Path $env:TEMP ('rf-smoke-config-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
        $global:SmokeWorkspaces.Add($cfg)
    }
    New-Item -ItemType Directory -Path $cfg -Force | Out-Null
    $lines = @('theme = "dark"', 'backdrop = "solid"') + $ExtraSettings
    Set-Content -LiteralPath (Join-Path $cfg 'settings.toml') -Value $lines -Encoding utf8
    $env:RUSTYFILES_CONFIG_DIR = $cfg
    return $cfg
}

function Remove-SmokeWorkspace {
    param([string]$Path)
    if (-not $Path) { return }
    if (-not (Test-Path -LiteralPath $Path)) { return }
    try { Remove-Item -LiteralPath $Path -Recurse -Force -ErrorAction SilentlyContinue } catch { }
    if ($global:SmokeWorkspaces) { [void]$global:SmokeWorkspaces.Remove($Path) }
}

function Remove-AllSmokeWorkspaces {
    # (an empty List is false in PowerShell; only a missing one skips the MRU-root cleanup)
    if ($null -eq $global:SmokeWorkspaces) { return }
    for ($i = $global:SmokeWorkspaces.Count - 1; $i -ge 0; $i--) {
        $path = $global:SmokeWorkspaces[$i]
        try {
            if (Test-Path -LiteralPath $path) {
                $item = Get-Item -LiteralPath $path -Force
                if ($item.PSIsContainer) {
                    Remove-Item -LiteralPath $path -Recurse -Force -ErrorAction SilentlyContinue
                } else {
                    Remove-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue
                }
            }
        } catch { }
    }
    $global:SmokeWorkspaces.Clear()
    if ($global:SmokeMruRoot) {
        Remove-Item -LiteralPath "HKCU:\$($global:SmokeMruRoot)" -Recurse -Force -ErrorAction SilentlyContinue
        $global:SmokeMruRoot = $null
    }
    Remove-Item Env:RUSTYFILES_MRU_ROOT -ErrorAction SilentlyContinue
}

# ---------------------------------------------------------------------------------------------
# Polling, process discovery and picker lifecycle
# ---------------------------------------------------------------------------------------------

function Wait-Until {
    param(
        [scriptblock]$Condition,
        [int]$TimeoutSeconds = 10,
        [int]$IntervalMs = 200,
        # What the caller is waiting for, for the timeout report.
        [string]$What = 'condition'
    )
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ((Get-Date) -lt $deadline) {
        $ok = $false
        try { $ok = [bool](& $Condition) } catch { $ok = $false }
        if ($ok) { return $true }
        Start-Sleep -Milliseconds $IntervalMs
    }
    # A wait that ends by its clock, not by what it watched, is a test problem: say where it was.
    $at = (Get-PSCallStack)[1]
    if ($at) {
        Write-Host ("wait: TIMEOUT {0}s for {1} ({2}:{3})" -f $TimeoutSeconds, $What, (Split-Path -Leaf $at.ScriptName), $at.ScriptLineNumber)
    } else {
        Write-Host ("wait: TIMEOUT {0}s for {1}" -f $TimeoutSeconds, $What)
    }
    return $false
}

# Rebuilds an argument line for Start-Process. (Start-Process joins a string[] with spaces and
# does not quote elements, so a temp folder with a space in its path would split.)
function ConvertTo-ProcessArgument {
    param([string]$Argument)
    if ($null -eq $Argument) { return '""' }
    if ($Argument -match '[\s"]') {
        return '"' + ($Argument -replace '"', '\"') + '"'
    }
    return $Argument
}

function Join-ProcessArguments {
    param([string[]]$Arguments)
    return (@($Arguments | ForEach-Object { ConvertTo-ProcessArgument -Argument $_ }) -join ' ')
}

function Test-UnderPath {
    param([string]$Path, [string]$Dir)
    if (-not $Path -or -not $Dir) { return $false }
    $prefix = $Dir.TrimEnd('\') + '\'
    return $Path.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)
}

function Get-PickerProcesses {
    param([string]$TargetDir = $global:SmokePickerDir)
    $found = @()
    foreach ($process in Get-Process -Name rustyfiles -ErrorAction SilentlyContinue) {
        $path = $null
        try { $path = $process.Path } catch { }
        if (Test-UnderPath -Path $path -Dir $TargetDir) { $found += $process }
    }
    return @($found)
}

function Get-PickerIds {
    param([string]$TargetDir = $global:SmokePickerDir)
    return @(Get-PickerProcesses -TargetDir $TargetDir | ForEach-Object { $_.Id })
}

<#
Starts control_probe.exe with the given probe arguments and waits for the NEW rustyfiles
process it starts (matched by executable path under target\<Profile>, by id not seen before, and
by start time) to show its main window. Returns an object even when the window never appears;
callers decide whether that is a SKIP or a FAIL.
#>
function Start-ProbePicker {
    param(
        [string[]]$Arguments = @(),
        [string]$LogPath,
        [int]$TimeoutSeconds = 25,
        [string]$Tag = 'probe'
    )
    $exe = $global:SmokeExe
    $targetDir = $global:SmokePickerDir
    $beforeIds = Get-PickerIds -TargetDir $targetDir
    if (-not $LogPath) {
        $LogPath = Join-Path $env:TEMP ('rf-smoke-{0}-{1}.log' -f ($Tag -replace '[^A-Za-z0-9_.-]', '_'), [guid]::NewGuid().ToString('N').Substring(0, 8))
        $global:SmokeWorkspaces.Add($LogPath)
    }
    Remove-Item -LiteralPath $LogPath -ErrorAction SilentlyContinue

    $launched = Get-Date
    $startArgs = @{
        FilePath               = $exe
        PassThru               = $true
        RedirectStandardOutput = $LogPath
    }
    if ($Arguments.Count -gt 0) {
        $startArgs['ArgumentList'] = (Join-ProcessArguments -Arguments $Arguments)
    }
    $probe = Start-Process @startArgs

    $picker = $null
    $hwnd = [IntPtr]::Zero
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ((Get-Date) -lt $deadline) {
        foreach ($candidate in Get-PickerProcesses -TargetDir $targetDir) {
            if ($beforeIds -contains $candidate.Id) { continue }
            $started = $null
            try { $started = $candidate.StartTime } catch { }
            if ($started -and $started -lt $launched.AddSeconds(-5)) { continue }
            try { $candidate.Refresh() } catch { continue }
            if ($candidate.HasExited) { continue }
            if ($candidate.MainWindowHandle -ne [IntPtr]::Zero) {
                $picker = $candidate
                $hwnd = $candidate.MainWindowHandle
                break
            }
        }
        if ($picker) { break }
        if ($probe.HasExited) { break }
        Start-Sleep -Milliseconds 250
    }

    return [pscustomobject]@{
        Probe     = $probe
        Picker    = $picker
        Hwnd      = $hwnd
        LogPath   = $LogPath
        Arguments = $Arguments
        Found     = [bool]($null -ne $picker -and $hwnd -ne [IntPtr]::Zero)
    }
}

function Stop-ProbePicker {
    param($Probe, [switch]$KeepProbe)
    if ($null -eq $Probe) { return }
    if ($Probe.Picker) {
        try { if (-not $Probe.Picker.HasExited) { Stop-Process -Id $Probe.Picker.Id -Force -ErrorAction SilentlyContinue } } catch { }
    }
    if (-not $KeepProbe -and $Probe.Probe) {
        try { if (-not $Probe.Probe.HasExited) { Stop-Process -Id $Probe.Probe.Id -Force -ErrorAction SilentlyContinue } } catch { }
    }
}

<#
A scenario that fails in the middle can leave the picker or its probe running. The runner calls
this between scenarios so one stuck window cannot hold the dialog of the next one (the process
search is limited to target\<Profile>: the user's own rustyfiles is never touched).
#>
function Stop-SmokeProcesses {
    param([string]$TargetDir = $global:SmokePickerDir)
    if (-not $TargetDir) { return }
    foreach ($p in @(Get-PickerProcesses -TargetDir $TargetDir)) {
        try { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue } catch { }
    }
    $probeExe = Join-Path $TargetDir 'examples\control_probe.exe'
    foreach ($p in @(Get-Process control_probe -ErrorAction SilentlyContinue)) {
        try { if ($p.Path -eq $probeExe) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue } } catch { }
    }
}

function Wait-NativeDialog {
    param([int]$ProcessId, [int]$TimeoutSeconds = 15)
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ((Get-Date) -lt $deadline) {
        $h = [RfSmoke]::Dialog([uint32]$ProcessId)
        if ($h -ne [IntPtr]::Zero) { return $h }
        Start-Sleep -Milliseconds 200
    }
    return [IntPtr]::Zero
}

function Wait-SecondaryWindow {
    param([IntPtr]$Primary, [int]$ProcessId, [int]$TimeoutSeconds = 8)
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ((Get-Date) -lt $deadline) {
        foreach ($w in [RfSmoke]::Windows([uint32]$ProcessId)) {
            if ($w -ne $Primary) { return [IntPtr]$w }
        }
        Start-Sleep -Milliseconds 250
    }
    return [IntPtr]::Zero
}

<#
Waits until one of the picker's own questions is up and returns the window keys go to.
With the smoke suite's solid background a question is an overlay inside the picker (no window of
its own); over glass it is a separate PopUp. The picker's log says the question came (the
markers below), which is the signal either way; a window of its own is looked for only briefly.
#>
function Wait-PickerPrompt {
    param([IntPtr]$Hwnd, [int]$ProcessId, [string[]]$Markers, [int]$TimeoutSeconds = 8)
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ((Get-Date) -lt $deadline) {
        $log = Get-DialogLog -ProcessId $ProcessId
        $marked = $false
        foreach ($marker in $Markers) {
            if ($marker -and $log.Contains($marker)) { $marked = $true; break }
        }
        if ($marked) {
            # (the windowed form over glass: give it a moment to appear, never a long wait)
            $windowed = [IntPtr]::Zero
            $look = (Get-Date).AddMilliseconds(600)
            while ((Get-Date) -lt $look -and $windowed -eq [IntPtr]::Zero) {
                foreach ($w in [RfSmoke]::Windows([uint32]$ProcessId)) {
                    if ($w -ne $Hwnd) { $windowed = [IntPtr]$w; break }
                }
                if ($windowed -eq [IntPtr]::Zero) { Start-Sleep -Milliseconds 100 }
            }
            # (the overlay is drawn on the next frame)
            Start-Sleep -Milliseconds 200
            return [pscustomobject]@{
                Shown = $true
                Hwnd  = $(if ($windowed -ne [IntPtr]::Zero) { $windowed } else { $Hwnd })
            }
        }
        Start-Sleep -Milliseconds 100
    }
    return [pscustomobject]@{ Shown = $false; Hwnd = $Hwnd }
}

# ---------------------------------------------------------------------------------------------
# Geometry and DPI
# ---------------------------------------------------------------------------------------------

function Get-PickerScale {
    param([IntPtr]$Hwnd)
    $dpi = [RfSmoke]::GetDpiForWindow($Hwnd)
    if ($dpi -le 0) { return 1.0 }
    return ($dpi / 96.0)
}

function Get-PickerRect {
    param([IntPtr]$Hwnd)
    $rect = New-Object RfSmoke+RECT
    [RfSmoke]::GetWindowRect($Hwnd, [ref]$rect) | Out-Null
    return [pscustomobject]@{
        Left   = $rect.Left
        Top    = $rect.Top
        Right  = $rect.Right
        Bottom = $rect.Bottom
        Width  = ($rect.Right - $rect.Left)
        Height = ($rect.Bottom - $rect.Top)
        Scale  = (Get-PickerScale -Hwnd $Hwnd)
    }
}

# ---------------------------------------------------------------------------------------------
# Input
#
# Invoke-PickerClick takes CLIENT logical pixels: the window's invisible frame (~11 logical px
# a side) is added and everything is scaled by GetDpiForWindow(hwnd) / 96.
# Invoke-PickerClickCorner takes logical distances from the window's right/bottom edges, and
# Invoke-PickerClickRaw takes logical window-relative coordinates (frame included), both scaled.
# ---------------------------------------------------------------------------------------------

function Invoke-NativeClick {
    param([int]$X, [int]$Y)
    [RfSmoke]::SetCursorPos($X, $Y) | Out-Null
    [RfSmoke]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero)
    [RfSmoke]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
}

function Invoke-PickerClick {
    param([IntPtr]$Hwnd, [int]$X, [int]$Y, [int]$SettleMs = 800)
    $r = Get-PickerRect -Hwnd $Hwnd
    $s = $r.Scale
    $bx = [int](11 * $s)
    $by = [int](11 * $s)
    Invoke-NativeClick -X ($r.Left + $bx + [int]($X * $s)) -Y ($r.Top + $by + [int]($Y * $s))
    if ($SettleMs -gt 0) { Start-Sleep -Milliseconds $SettleMs }
}

function Invoke-PickerClickCorner {
    param([IntPtr]$Hwnd, [int]$Right, [int]$Bottom, [int]$SettleMs = 800)
    $r = Get-PickerRect -Hwnd $Hwnd
    $s = $r.Scale
    Invoke-NativeClick -X ($r.Right - [int]($Right * $s)) -Y ($r.Bottom - [int]($Bottom * $s))
    if ($SettleMs -gt 0) { Start-Sleep -Milliseconds $SettleMs }
}

function Invoke-PickerClickRaw {
    param([IntPtr]$Hwnd, [int]$X, [int]$Y, [int]$SettleMs = 400)
    $r = Get-PickerRect -Hwnd $Hwnd
    $s = $r.Scale
    Invoke-NativeClick -X ($r.Left + [int]($X * $s)) -Y ($r.Top + [int]($Y * $s))
    if ($SettleMs -gt 0) { Start-Sleep -Milliseconds $SettleMs }
}

<#
A posted key with its scan code: GPUI's key mapping needs the scan code, which a bare
WM_KEYDOWN lacks. Posting always reaches this window, so no foreground is required. The
extended-key flag is set for the navigation/edit keys as Windows does.
#>
function Invoke-PickerKey {
    param([IntPtr]$Hwnd, [int]$Vk, [switch]$Extended, [int]$DelayMs = 350)
    $scan = [int64][RfSmoke]::MapVirtualKeyW([uint32]$Vk, 0)
    $ext = 0
    if ($Extended -or ($Vk -ge 0x21 -and $Vk -le 0x28) -or $Vk -eq 0x2D -or $Vk -eq 0x2E) { $ext = 1 }
    $down = [IntPtr]([int64]((($scan -shl 16) -bor 1) -bor ($ext -shl 24)))
    $up = [IntPtr]([int64](0xC0000000 -bor (($scan -shl 16) -bor 1) -bor ($ext -shl 24)))
    [RfSmoke]::PostMessageW($Hwnd, 0x0100, [IntPtr]$Vk, $down) | Out-Null
    [RfSmoke]::PostMessageW($Hwnd, 0x0101, [IntPtr]$Vk, $up) | Out-Null
    if ($DelayMs -gt 0) { Start-Sleep -Milliseconds $DelayMs }
}

function Invoke-PickerEnter {
    param([IntPtr]$Hwnd, [int]$DelayMs = 350)
    Invoke-PickerKey -Hwnd $Hwnd -Vk 0x0D -DelayMs $DelayMs
}

function Invoke-PickerText {
    param([IntPtr]$Hwnd, [string]$Text, [int]$DelayMs = 30)
    foreach ($ch in $Text.ToCharArray()) {
        [RfSmoke]::PostMessageW($Hwnd, 0x0102, [IntPtr][int]$ch, [IntPtr]::Zero) | Out-Null
        if ($DelayMs -gt 0) { Start-Sleep -Milliseconds $DelayMs }
    }
}

<#
Alt + a letter. The picker reads Alt from the keyboard state of the thread that gets the keys
(GetKeyState); a posted message alone does not set it. Attach to the picker's thread, put Alt
down in the shared state and post WM_SYSKEYDOWN/UP. When the attach is refused, inject a real
Alt+key with keybd_event (that path needs the picker to be the foreground window).
#>
function Invoke-AltKey {
    param([IntPtr]$Hwnd, [int]$Vk)
    $processId = [uint32]0
    $threadId = [RfSmoke]::GetWindowThreadProcessId($Hwnd, [ref]$processId)
    $me = [RfSmoke]::GetCurrentThreadId()
    $attached = [RfSmoke]::AttachThreadInput($me, $threadId, $true)
    if ($attached) {
        $state = New-Object byte[] 256
        [RfSmoke]::GetKeyboardState($state) | Out-Null
        $state[0x12] = 0x80
        $set = [RfSmoke]::SetKeyboardState($state)
        $scan = [int64][RfSmoke]::MapVirtualKeyW([uint32]$Vk, 0)
        $down = [IntPtr]([int64](0x20000000 -bor ($scan -shl 16) -bor 1))
        $up = [IntPtr]([int64](0xE0000000 -bor ($scan -shl 16) -bor 1))
        [RfSmoke]::PostMessageW($Hwnd, 0x0104, [IntPtr]$Vk, $down) | Out-Null
        Start-Sleep -Milliseconds 120
        [RfSmoke]::PostMessageW($Hwnd, 0x0105, [IntPtr]$Vk, $up) | Out-Null
        $state[0x12] = 0
        [RfSmoke]::SetKeyboardState($state) | Out-Null
        [RfSmoke]::AttachThreadInput($me, $threadId, $false) | Out-Null
        return [pscustomobject]@{ Attached = $true; SetState = $set; Error = 0 }
    }

    $err = [RfSmoke]::GetLastError()
    [RfSmoke]::keybd_event(0x12, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 120
    [RfSmoke]::keybd_event([byte]$Vk, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 80
    [RfSmoke]::keybd_event([byte]$Vk, 0, 2, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 80
    [RfSmoke]::keybd_event(0x12, 0, 2, [UIntPtr]::Zero)
    return [pscustomobject]@{ Attached = $false; SetState = $false; Error = $err }
}

<#
Ctrl + a key, for the picker's Ctrl+T / Ctrl+Tab shortcuts. Same thread-attach and keyboard-state
approach as Invoke-AltKey, with the normal WM_KEYDOWN path Ctrl uses.
#>
function Invoke-CtrlKey {
    param([IntPtr]$Hwnd, [int]$Vk)
    $processId = [uint32]0
    $threadId = [RfSmoke]::GetWindowThreadProcessId($Hwnd, [ref]$processId)
    $me = [RfSmoke]::GetCurrentThreadId()
    $attached = [RfSmoke]::AttachThreadInput($me, $threadId, $true)
    if ($attached) {
        $state = New-Object byte[] 256
        [RfSmoke]::GetKeyboardState($state) | Out-Null
        $state[0x11] = 0x80
        $set = [RfSmoke]::SetKeyboardState($state)
        $scan = [int64][RfSmoke]::MapVirtualKeyW([uint32]$Vk, 0)
        $down = [IntPtr]([int64](($scan -shl 16) -bor 1))
        $up = [IntPtr]([int64](0xC0000000 -bor (($scan -shl 16) -bor 1)))
        [RfSmoke]::PostMessageW($Hwnd, 0x0100, [IntPtr]$Vk, $down) | Out-Null
        Start-Sleep -Milliseconds 120
        [RfSmoke]::PostMessageW($Hwnd, 0x0101, [IntPtr]$Vk, $up) | Out-Null
        $state[0x11] = 0
        [RfSmoke]::SetKeyboardState($state) | Out-Null
        [RfSmoke]::AttachThreadInput($me, $threadId, $false) | Out-Null
        return [pscustomobject]@{ Attached = $true; SetState = $set; Error = 0 }
    }

    $err = [RfSmoke]::GetLastError()
    [RfSmoke]::keybd_event(0x11, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 120
    [RfSmoke]::keybd_event([byte]$Vk, 0, 0, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 80
    [RfSmoke]::keybd_event([byte]$Vk, 0, 2, [UIntPtr]::Zero)
    Start-Sleep -Milliseconds 80
    [RfSmoke]::keybd_event(0x11, 0, 2, [UIntPtr]::Zero)
    return [pscustomobject]@{ Attached = $false; SetState = $false; Error = $err }
}

# ---------------------------------------------------------------------------------------------
# Foreground / desktop availability
# ---------------------------------------------------------------------------------------------

<#
True when this session has an interactive desktop: the process is user-interactive, there is a
foreground window, and the cursor can be read. A locked or secure desktop fails the last two.
#>
function Test-DesktopAvailable {
    try {
        if (-not [Environment]::UserInteractive) { return $false }
        if ([RfSmoke]::GetForegroundWindow() -eq [IntPtr]::Zero) { return $false }
        $point = New-Object RfSmoke+POINT
        if (-not [RfSmoke]::GetCursorPos([ref]$point)) { return $false }
        return $true
    } catch {
        return $false
    }
}

<#
Raises the picker to the top and waits for it to become the foreground window. When the window
manager refuses, attach to the current foreground thread (the same trick the mnemonic probe
uses) and, if asked, click an inert spot on the picker's tab strip. Returns $true when the
picker really holds the front. Needed only by pointer input and Alt mnemonics.
#>
function Set-PickerForeground {
    param([IntPtr]$Hwnd, [int]$TimeoutSeconds = 5, [switch]$ClickInert)

    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ((Get-Date) -lt $deadline) {
        if ([RfSmoke]::GetForegroundWindow() -eq $Hwnd) { return $true }

        [RfSmoke]::SetWindowPos($Hwnd, [IntPtr](-1), 0, 0, 0, 0, (0x0001 -bor 0x0002 -bor 0x0040)) | Out-Null
        [RfSmoke]::ShowWindow($Hwnd, 9) | Out-Null
        [RfSmoke]::BringWindowToTop($Hwnd) | Out-Null

        # A background process may take the foreground only while attached to the thread that
        # has it now.
        $fg = [RfSmoke]::GetForegroundWindow()
        $fgProcessId = [uint32]0
        $fgThread = [RfSmoke]::GetWindowThreadProcessId($fg, [ref]$fgProcessId)
        $me = [RfSmoke]::GetCurrentThreadId()
        $attached = [RfSmoke]::AttachThreadInput($me, $fgThread, $true)
        [RfSmoke]::SetForegroundWindow($Hwnd) | Out-Null
        [RfSmoke]::BringWindowToTop($Hwnd) | Out-Null

        if ($ClickInert) {
            $r = Get-PickerRect -Hwnd $Hwnd
            $s = $r.Scale
            [RfSmoke]::SetCursorPos($r.Left + [int](120 * $s), $r.Top + [int](38 * $s)) | Out-Null
            [RfSmoke]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero)
            [RfSmoke]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
        }
        if ($attached) { [RfSmoke]::AttachThreadInput($me, $fgThread, $false) | Out-Null }

        if ([RfSmoke]::GetForegroundWindow() -eq $Hwnd) { return $true }
        Start-Sleep -Milliseconds 200
    }
    return $false
}

# ---------------------------------------------------------------------------------------------
# Logs
# ---------------------------------------------------------------------------------------------

<#
Lines of %LOCALAPPDATA%\rustyfiles\dialog.log that carry "[<ProcessId>]". The log is shared by
every rustyfiles process on the machine, so always filter: the app's DLL lines (show ->,
OnOverwrite, OverwriteCheck answers, SetFilter "N of M hidden", fallback lines) carry the probe
PID, while the picker's own lines (create test failed, save target, navigation refused) carry
the picker PID.
#>
function Get-DialogLog {
    param([int]$ProcessId, [string]$Path)
    if (-not $Path) { $Path = Join-Path $env:LOCALAPPDATA 'rustyfiles\dialog.log' }
    if (-not (Test-Path -LiteralPath $Path)) { return '' }
    $needle = '[' + $ProcessId + ']'
    $lines = @()
    try {
        $lines = @(Get-Content -LiteralPath $Path -ErrorAction SilentlyContinue | Where-Object { $_.Contains($needle) })
    } catch { }
    return ($lines -join "`r`n")
}

function Get-ProbeLog {
    param([string]$Path, [int]$Tail = 0)
    if (-not $Path -or -not (Test-Path -LiteralPath $Path)) { return '' }
    $lines = @()
    try {
        if ($Tail -gt 0) {
            $lines = @(Get-Content -LiteralPath $Path -Tail $Tail -ErrorAction SilentlyContinue)
        } else {
            $lines = @(Get-Content -LiteralPath $Path -ErrorAction SilentlyContinue)
        }
    } catch { }
    return ($lines -join "`r`n")
}

function Write-LogTail {
    param([string]$Text, [int]$Lines = 30, [string]$Prefix = '  actual: ')
    if (-not $Text) { Write-Host ($Prefix + '(empty)'); return }
    $tail = @($Text -split "`r?`n")
    $tail = @($tail | Select-Object -Last $Lines)
    foreach ($line in $tail) { Write-Host ($Prefix + $line) }
}

function Show-SmokeDiagnostics {
    param(
        $Probe,
        [int]$PickerProcessId = 0,
        [int]$Lines = 30,
        [string]$ProbeLogPath = ''
    )
    $logPath = $ProbeLogPath
    if (-not $logPath -and $Probe) { $logPath = $Probe.LogPath }
    if ($logPath) {
        $probeText = Get-ProbeLog -Path $logPath -Tail $Lines
        if ($probeText) {
            Write-Host "--- probe log (last $Lines lines) ---"
            Write-Host $probeText
        }
    }
    if ($Probe -and $Probe.Probe) {
        $probePid = $Probe.Probe.Id
        $dllText = Get-DialogLog -ProcessId $probePid
        if ($dllText) {
            Write-Host "--- dialog.log for the probe [$probePid] (last $Lines lines) ---"
            Write-LogTail -Text $dllText -Lines $Lines -Prefix '  '
        }
    }
    if ($PickerProcessId -gt 0) {
        $pickerText = Get-DialogLog -ProcessId $PickerProcessId
        if ($pickerText) {
            Write-Host "--- dialog.log for the picker [$PickerProcessId] (last $Lines lines) ---"
            Write-LogTail -Text $pickerText -Lines $Lines -Prefix '  '
        }
    }
}

# ---------------------------------------------------------------------------------------------
# Assertions and the final verdict
#
# Every assertion prints "ok: ..." on success and "MISSING: ..." (plus expected and actual) on
# failure, and increments the shared failure count. "$name smoke: PASS|FAIL|SKIP" is printed
# once, by Complete-Smoke / Skip-Smoke.
# ---------------------------------------------------------------------------------------------

function Add-SmokeFailure {
    param([string]$Message)
    $global:SmokeFailures++
    Write-Host "MISSING: $Message"
}

function Assert-Contains {
    param([string]$Text, [string]$Needle, [string]$Label, [int]$TailLines = 30)
    if ($null -eq $Text) { $Text = '' }
    if ($Text.Contains($Needle)) {
        if (-not $Label) { $Label = $Needle }
        Write-Host "ok: $Label"
        return $true
    }
    if (-not $Label) { $Label = $Needle }
    $global:SmokeFailures++
    Write-Host "MISSING: $Label"
    Write-Host "  expected: $Needle"
    Write-Host "  actual (last $TailLines lines):"
    Write-LogTail -Text $Text -Lines $TailLines -Prefix '    '
    return $false
}

function Assert-NotContains {
    param([string]$Text, [string]$Needle, [string]$Label, [int]$TailLines = 30)
    if ($null -eq $Text) { $Text = '' }
    if (-not $Text.Contains($Needle)) {
        if (-not $Label) { $Label = "no '$Needle'" }
        Write-Host "ok: $Label"
        return $true
    }
    if (-not $Label) { $Label = "no '$Needle'" }
    $global:SmokeFailures++
    Write-Host "MISSING: $Label"
    Write-Host "  expected: the text must NOT contain: $Needle"
    Write-Host "  actual (last $TailLines lines):"
    Write-LogTail -Text $Text -Lines $TailLines -Prefix '    '
    return $false
}

function Assert-Equal {
    param([object]$Actual, [object]$Expected, [string]$Label)
    $a = if ($null -eq $Actual) { '' } else { [string]$Actual }
    $e = if ($null -eq $Expected) { '' } else { [string]$Expected }
    if ($a -eq $e) {
        if (-not $Label) { $Label = "$e" }
        Write-Host "ok: $Label"
        return $true
    }
    if (-not $Label) { $Label = 'values are equal' }
    $global:SmokeFailures++
    Write-Host "MISSING: $Label"
    Write-Host "  expected: $e"
    Write-Host "  actual:   $a"
    return $false
}

function Assert-Match {
    param([string]$Text, [string]$Regex, [string]$Label, [int]$TailLines = 30)
    if ($null -eq $Text) { $Text = '' }
    if ([regex]::IsMatch($Text, $Regex)) {
        if (-not $Label) { $Label = "/$Regex/" }
        Write-Host "ok: $Label"
        return $true
    }
    if (-not $Label) { $Label = "/$Regex/" }
    $global:SmokeFailures++
    Write-Host "MISSING: $Label"
    Write-Host "  expected match: $Regex"
    Write-Host "  actual (last $TailLines lines):"
    Write-LogTail -Text $Text -Lines $TailLines -Prefix '    '
    return $false
}

function Assert-True {
    param([bool]$Condition, [string]$Label, [string]$Detail)
    if ($Condition) {
        Write-Host "ok: $Label"
        return $true
    }
    $global:SmokeFailures++
    Write-Host "MISSING: $Label"
    if ($Detail) { Write-Host "  expected: $Detail" }
    Write-Host '  actual: the condition was false'
    return $false
}

# Compares the probe's final "result: <path>" line with the expected path.
function Assert-Result {
    param([string]$Text, [string]$Expected, [string]$Label)
    if ($null -eq $Text) { $Text = '' }
    $line = ($Text -split "`r?`n" | Where-Object { $_ -match '^result:\s*' } | Select-Object -Last 1)
    $actual = if ($line) { ($line -replace '^result:\s*', '') } else { '' }
    $expectedValue = $Expected
    if ($Expected -match '^result:\s*(.*)$') { $expectedValue = $Matches[1] }
    if ($actual -eq $expectedValue) {
        if (-not $Label) { $Label = "the answer is $expectedValue" }
        Write-Host "ok: $Label"
        return $true
    }
    if (-not $Label) { $Label = "the answer is $expectedValue" }
    $global:SmokeFailures++
    Write-Host "MISSING: $Label"
    Write-Host "  expected: result: $expectedValue"
    Write-Host "  actual:   result: $actual"
    return $false
}

function Complete-Smoke {
    param([string]$Name)
    $failures = $global:SmokeFailures
    Remove-AllSmokeWorkspaces
    if ($failures -gt 0) {
        Write-Host "$Name smoke: FAIL ($failures failure(s))"
        exit 1
    }
    Write-Host "$Name smoke: PASS"
    exit 0
}

function Skip-Smoke {
    param([string]$Name, [string]$Reason = 'not runnable here')
    Write-Host "SKIP: $Reason"
    Remove-AllSmokeWorkspaces
    Write-Host "$Name smoke: SKIP"
    exit 0
}
