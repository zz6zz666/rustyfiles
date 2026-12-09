# rustyfiles genie helper (experiment)

MacDock's minimize/restore ("genie") effect for rustyfiles' dock, run as a small helper process. This is a personal
experiment on the `experiment/dock-genie` branch, not part of a release.

## What is copied and what is not

Copied from MacDock, almost unchanged:

- `Genie.cs` — the stand-in thumbnail, the screen copy, the restore cache, the event hooks
- `GenieGpu.cs` — the compositor (GPU) flight
- `Vsync.cs` — `VsyncDriver` from `mac-dock/Anim.cs`

Everything else in this folder is a stub (`Stubs.cs`) or the helper's own entry point (`Program.cs`). No MacDock dock,
menu bar, island, settings window, Launchpad, tray, previews, minimized-window tiles, Stage Manager or updater is
included. The Settings-preview entry point and the preview window were removed with the effect's other callers.

## Build

```
powershell -ExecutionPolicy Bypass -File tools\genie-helper\build.ps1
```

The in-box .NET Framework compiler is enough; no Visual Studio. Output: `rustyfiles-genie.exe` in this folder.
`genie.manifest` makes the process per-monitor DPI aware (the effect uses physical pixels).

## Run

The dock process starts it by itself when the exe is here (or next to `rustyfiles.exe`, or named by
`RUSTYFILES_GENIE_HELPER`), whether the dock runs beside Explorer or as the shell at sign-in. While it runs, the dock
answers `HSHELL_GETMINRECT` with TRUE so that Windows drops its own minimize flight; maximize, snap and the rest of
Windows' animation are left alone. The window being minimized has its own DWM transition off for the length of the
effect, so its native fade does not show under the shrinking picture. On the graphics card the stand-in is taken away
once the first frame is composed.

`RUSTYFILES_GENIE=0` turns it off.

The screen copy taken when a window is minimized is kept for its restore; the flight is drawn as one bitmap per frame.
The animation canvas is the union of the window and the icon, not the screen: a window that reaches past a screen edge
keeps its real position and size, and Windows clips only what is off the monitors. The picture itself is the on-screen
part of the window.

The effect's own settings are environment variables, because the helper has no settings file:

- `RUSTYFILES_GENIE_STYLE` = `genie` (default) | `scale` | `fade`
- `RUSTYFILES_GENIE_SPEED` = `slow` | `normal` (default) | `fast` | `veryfast`
- `RUSTYFILES_GENIE_GPU` = `1` (default) | `0`

Log: `%TEMP%\rustyfiles-genie.log`.

## Try it without touching the real profile

Stop the running dock first (the dock is one instance per session), then from the repository root:

```
set RUSTYFILES_CONFIG_DIR=D:\Temp\rf-genie-test
set RUSTYFILES_MULTI_INSTANCE=1
target\debug\rustyfiles.exe --dock
```

Minimize a window with its title-bar button (the picture is prepared in the background while the pointer is on the
title bar; nothing is drawn over the window before the minimize starts), or by clicking its dock icon. Restore it by
clicking the dock icon. The helper's log should show the requests. Closing the dock process also stops the helper.
