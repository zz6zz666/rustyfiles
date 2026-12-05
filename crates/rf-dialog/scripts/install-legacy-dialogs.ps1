# Installs the old-API dialog hook as a logon task (run this from an elevated PowerShell):
#
#   powershell -ExecutionPolicy Bypass -File install-legacy-dialogs.ps1
#   powershell -ExecutionPolicy Bypass -File install-legacy-dialogs.ps1 -Uninstall
#
# It copies rustyfiles-legacy-launch.exe, rustyfiles-dialog-hook.exe and
# rustyfiles-dialog-hook-x86.exe to %ProgramData%\rustyfiles\legacy, gives that folder an
# administrator-only write ACL (standard users may read and execute), and registers the
# "rustyfiles legacy dialogs" task: at sign-in, hidden, as the user with the highest token,
# running the launcher in ProgramData.
#
# The launcher starts the injectors; the injectors still load the dialog DLL from the per-user
# registration under HKCU. Use -NoRun to register without starting it now.
param(
    [switch]$Uninstall,
    [switch]$NoRun,
    [string]$Source = $PSScriptRoot
)
$ErrorActionPreference = 'Stop'
$taskName = 'rustyfiles legacy dialogs'
$dest = Join-Path $env:ProgramData 'rustyfiles\legacy'
$launcher = Join-Path $dest 'rustyfiles-legacy-launch.exe'

function Assert-Admin {
    $principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'Run this from an elevated PowerShell (the logon task needs the highest token to hook elevated apps).'
    }
}

function Stop-Hooks {
    Get-Process rustyfiles-dialog-hook, rustyfiles-dialog-hook-x86 -ErrorAction SilentlyContinue | Stop-Process -Force
}

if ($Uninstall) {
    Assert-Admin
    Unregister-ScheduledTask -TaskName $taskName -Confirm:$false -ErrorAction SilentlyContinue
    Stop-Hooks
    Remove-Item $dest -Recurse -Force -ErrorAction SilentlyContinue
    Write-Host "Removed the '$taskName' task and $dest."
    Write-Host 'The per-user COM registration is untouched: COM apps and a manually started injector keep working.'
    return
}

Assert-Admin
$needed = @('rustyfiles-legacy-launch.exe', 'rustyfiles-dialog-hook.exe', 'rustyfiles-dialog-hook-x86.exe')
foreach ($name in $needed) {
    $path = Join-Path $Source $name
    if (-not (Test-Path $path)) { throw "Not found: $path (build rf-dialog first; the binaries are in target\release and target\i686-pc-windows-msvc\release)." }
}
# Start from a folder nobody but an administrator can change. The ACL goes on the empty folder:
# files copied into it inherit those entries. (Applying `/grant:r ... /T` after the copy left the
# files with no entries at all, and even an elevated shell could not read them.)
if (Test-Path $dest) {
    & takeown.exe /F $dest /R /D Y | Out-Null
    & icacls.exe $dest /reset /T /C | Out-Null
    Remove-Item $dest -Recurse -Force
}
New-Item -ItemType Directory $dest -Force | Out-Null
$acl = & icacls.exe $dest /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-32-545:(OI)(CI)RX' 2>&1
if ($LASTEXITCODE -ne 0) { throw "Could not set the ACL on ${dest}: $acl" }
foreach ($name in $needed) { Copy-Item (Join-Path $Source $name) (Join-Path $dest $name) -Force }

# A previous copy from another location (the old manual start) would make the new injectors exit:
# one hook of each bitness is enough.
Stop-Hooks

$user = [Security.Principal.WindowsIdentity]::GetCurrent().Name
$action = New-ScheduledTaskAction -Execute $launcher
$trigger = New-ScheduledTaskTrigger -AtLogOn -User $user
$principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Highest
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero) -Hidden -StartWhenAvailable -MultipleInstances IgnoreNew
Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger -Principal $principal -Settings $settings -Force `
    -Description 'Starts the rustyfiles hooks for the old Open/Save/folder APIs (GetOpenFileName, GetSaveFileName, SHBrowseForFolder) at sign-in.' | Out-Null
Write-Host "Registered '$taskName' for $user (at sign-in, highest token)."

if (-not $NoRun) {
    Start-ScheduledTask -TaskName $taskName
    $deadline = (Get-Date).AddSeconds(75)
    do {
        Start-Sleep -Milliseconds 500
        $hooks = @(Get-Process rustyfiles-dialog-hook, rustyfiles-dialog-hook-x86 -ErrorAction SilentlyContinue)
    } while ($hooks.Count -lt 2 -and (Get-Date) -lt $deadline)
    $info = Get-ScheduledTaskInfo -TaskName $taskName
    Write-Host ("Task result: {0}; injectors running: {1}" -f $info.LastTaskResult, $hooks.Count)
    $log = Join-Path $env:LOCALAPPDATA 'rustyfiles\legacy-hook.log'
    if (Test-Path $log) { Get-Content $log -Tail 6 }
}
