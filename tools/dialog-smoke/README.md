# Open / Save dialog smoke suite

End-to-end checks for the rustyfiles picker. Each scenario runs the real
`target\<Profile>\examples\control_probe.exe`, which asks the real wrapper for a dialog; the
wrapper starts a real `rustyfiles.exe` picker. The scenarios drive that picker with posted keys
and (where the desktop allows it) pointer input, then assert on the probe's output and on
`%LOCALAPPDATA%\rustyfiles\dialog.log`. They complement `cargo test -p rf-dialog` and the
deterministic `semantics` test: the GUI scenarios cover only what needs a
real window (layout order, Tab stops, pointer activation, real files, a real held share).

## Prerequisites

- Windows 10/11 with Windows PowerShell 5.1 (`powershell.exe`). The scripts use no
  PowerShell 7 syntax.
- A build of the picker and the probe. `fast` (the default) matches the working profile:

  ```
  cargo build --profile fast -p rf-app --bin rustyfiles
  cargo build --profile fast -p rf-dialog --examples
  ```

  For `-Profile release`, use `cargo build --release -p rf-app --bin rustyfiles` and
  `cargo build --release -p rf-dialog --examples`.
- No administrator rights. The refusal scenario toggles an ACL on a folder inside its own temp
  workspace and restores it in `finally`. The UNC scenario reads the local `C$` administrative
  share; if the account cannot reach it, the scenario SKIPs (nothing is elevated).

The suite does **not** change the user's dialog registration, IFEO, or the ExecutionPolicy. The
`name-history` scenario writes only its own temporary HKCU test key and removes it. If your
machine blocks local scripts, unblocking them or choosing a policy is your call; the runner only invokes
`powershell.exe -NoProfile -File`.

## Running

```
powershell -NoProfile -File tools\dialog-smoke\run.ps1
powershell -NoProfile -File tools\dialog-smoke\run.ps1 -Profile release
powershell -NoProfile -File tools\dialog-smoke\run.ps1 -Only keyboard,names
powershell -NoProfile -File tools\dialog-smoke\run.ps1 -SkipDesktop
```

- `-Profile fast|release` (default `fast`) selects `target\<Profile>`.
- `-Only a,b,c` runs just those scenarios, in the order given.
- `-SkipDesktop` records `mouse`, `mnemonic`, `navigation`, `multi`, `phone-multi`,
  `phone-options`, `phone-pin`, `wsl`, `hidden`, `wildcard` and `name-history` as `SKIP` without
  running them. Use it on a locked or remote desktop where pointer input and the foreground
  cannot be had.
- The repo root defaults to the checkout containing this folder; `-Root <path>` overrides it.
  Each scenario accepts the same `-Profile` / `-Root` and can be run alone.
- Exit code: `1` if any scenario failed, `2` for a missing build or bad `-Only` name, `0`
  otherwise (including SKIPs).

Each scenario prints `ok:` lines, `MISSING:` lines with the expected and actual values (and a
bounded log tail), and ends with `<name> smoke: PASS|FAIL|SKIP`. The runner prints an aggregate
`PASS n  FAIL n  SKIP n` summary.

## Scenarios

| file | needs desktop | what it checks |
| --- | --- | --- |
| `keyboard.ps1` | no* | Tab order through the full control set, Space on a push button and check box, arrows in the radio list, Space opening a menu / combo popup, Tab to the split Open button and Down opening its item list (the chosen item answers the dialog), Tab into an edit box, Cancel, and Escape from the strip. |
| `previous-versions.ps1` | no* | The split list's system "Show previous versions" item: for a file, a folder, a UNC file (`IsLocal=0`), and a file under `SetNavigationRoot`, choose the third item from the keyboard and assert the dialog navigated to the shell's Previous Versions results folder (the probe's `--probe-folder` parsing name) and stayed open with no answer. Back leaves the results folder; a refused `OnFolderChanging` keeps the command from moving. |
| `mapped-drive.ps1` | no | A drive mapped to the machine's `C$` share: the previous-versions query carries the share's UNC path and `IsLocal:000b=0`, not `\\localhost\Z$`. SKIP when loopback SMB refuses the mapping. |
| `mouse.ps1` | yes | Clicking the edit box and opening the menu raises `OnControlActivating` (ids 14 and 15). |
| `mnemonic.ps1` | yes | Alt+P presses `&Press me`, Alt+T toggles `&Toggle me`, Alt+Z does nothing. |
| `names.ps1` | no* | Invalid Save name keeps the dialog open; `FOS_NOVALIDATE` answers it; a relative path; a trailing dot is dropped in Save and Open; an invalid Open name, a missing Open file and a Save folder that is not there keep the dialog open. |
| `shortcut.ps1` | no* | An Open answers a `.lnk` to a file as its target, walks into a link to a folder (the dialog stays), leaves a folder link out of a multi answer, and `FOS_NODEREFERENCELINKS` answers the link itself. |
| `shortcut-options.ps1` | no* | `FOS_STRICTFILETYPES` and `FOS_NOREADONLYRETURN` on a `.lnk`'s resolved target: a matching writable target answers; a wrong-type or read-only target shows the message and stays. |
| `unc.ps1` | no* | A folder opened through `\\localhost\<drive>$`: the listing, Down selection, and an answer that keeps the UNC path. SKIP when the admin share is unreachable. |
| `wsl.ps1` | yes | A WSL distribution's `\\wsl.localhost\<distro>\tmp\...` folder: Open answers the selected file by its UNC path, and Save answers the typed name in the same UNC folder. No WSL-specific picker case is involved. SKIP when WSL or a distribution is unavailable. |
| `long-path.ps1` | no* | A >260-character folder (made through `\\?\`) opened by its normal path; the answer is the 8.3 short form, as Windows' own dialog answers it. SKIP when the shell cannot resolve the deep path. |
| `wildcard.ps1` | yes | `*.md` typed into the name box filters the list (the dialog stays), a click picks the only match, and the filter stays on after walking into a folder. |
| `hidden.ps1` | yes | `FOS_FORCESHOWHIDDEN` lists and picks a hidden file; without the bit the same file is not in the list. The file is picked with a click. |
| `many-files.ps1` | no* | 20,005 files: the `IShellItemFilter` is asked as `20000 of 20000` and `5 of 5` (batches). Slow. |
| `save-flow.ps1` | no* | `OnOverwrite` refuse (win.ini) keeps the dialog open and accept (explorer.exe) answers; `FOS_CREATEPROMPT` Enter creates without creating the file, Escape declines and stays. |
| `name-history.ps1` | yes | The name box's arrow opens the file type's `OpenSavePidlMRU` history (a seeded test key, not the user's list); Alt+Down opens the same list; the chosen entry's path lands in the name box, and answering the (then missing) name writes the file type and all-files lists. |
| `runtime-updates.ps1` | no* | While the dialog is open, the app's `SetTitle` changes the picker window's title, `SetOkButtonLabel` and `SetFileTypeIndex` reach the button and listing, its `SetFileName` / `SetDefaultExtension` are what Save answers (`runtime-name.txt`), and its `Close` closes the picker and makes `Show` answer `ERROR_CANCELLED`. |
| `create-order.ps1` | no* | `OnFileOk` is asked before the create question: a probe refusing with `--refuse-ok` keeps the dialog open and no create question appears. |
| `refusals.ps1` | no* | A denied folder's create test keeps the dialog open and the same name succeeds once writable; a read-only existing file asks `OnOverwrite` and yes answers it; a >255-character name is refused before the folder is examined. Restores the ACL and the read-only bit in `finally`. |
| `filter.ps1` | no* | `--filter-on-button` calls `SetFilter` while open (`of 2 hidden`), and a file added by the watcher is filtered too (`of 3 hidden`). |
| `navigation.ps1` | yes | Up allowed / Back refused by `OnFolderChanging`; `--deny-nav` refuses Up; `--nav-root` allows Up inside the root and refuses it above; a tab switch asks and is gated, and Save stays in B. |
| `multi.ps1` | yes | Ctrl+A + Open answers all three files (`picked 3 item(s)`); `--pick-folder` answers `SubFolder`. |
| `phone-multi.ps1` | yes | A connected MTP phone: start at its storage through the shell's children (`--folder-device`), Ctrl+A + Open, and assert `GetResults` and the DLL's `picked N item(s)` agree on more than one item; then answer one phone file and check its shell item and displayed name. SKIP without a device. |
| `phone-options.ps1` | yes | On the same phone: `FOS_STRICTFILETYPES` answers a matching file and refuses another type by the shown name; `FOS_FORCEFILESYSTEM` refuses a phone shell item; `SetNavigationRoot` on the storage allows a child folder and refuses Up above it; a relative path typed in the name box resolves through the shell; Save at the device root shows “Cannot save here”, while Save in the storage root and a subfolder creates the file and answers its shell item (then deletes it). SKIP without a device. |
| `phone-pin.ps1` | yes | The dialog's start-folder pin on the phone: pressing it stores the storage's parsing name under `dialog_folders`, and the next dialog for the same app opens at the storage even when the app asks for `C:\Windows`. SKIP without a device or foreground. |
| `share.ps1` | no* | Under `FOS_SHAREAWARE` a held file raises `OnShareViolation`: ACCEPT answers, REFUSE keeps the dialog open, and a DEFAULT answer shows the picker's file-in-use message. Without the bit the app is not asked and the message shows. The file handle is released in `finally`. |
| `props.ps1` | no* | `ApplyProperties` writes and reads back the title on a real PNG; a title typed into the collected `System.Title` field comes back in `GetProperties`; a number typed into `System.Rating` (`VT_UI4`) comes back as a number. |
| `fallback.ps1` | no* | No picker beside the probe and `RUSTYFILES_DIALOG_OFF` fall back to Windows' dialog with one opening event round (`ERROR_CANCELLED` on close); killing the picker makes the DLL fall back. |
| `edge-cases.ps1` | no* | Two dialogs at once answer their own apps; killing the host closes its picker. |

`*` posted keys and window messages still need a desktop to host the windows, but not a usable
foreground/cursor: these scenarios try and only SKIP when no picker window appears.

## Design notes

- **No screenshots.** Every check is an event, a log line, or the probe's result; the suite
  contains no screen-copy code.
- **DPI.** Window placement is computed from `GetDpiForWindow(hwnd) / 96`. `Invoke-PickerClick`
  takes client logical pixels and adds the ~11 px invisible frame per side; the corner helper
  takes logical distances from the window's bottom-right. The layout coordinates were measured
  at 100 % on a 1100 x 700 logical window.
- **Isolation.** Every run gets fresh unique directories under `%TEMP%` and its own
  `RUSTYFILES_CONFIG_DIR` with a `settings.toml` (`theme = "dark"`, `backdrop = "solid"`, plus
  per-scenario extras). `RUSTYFILES_MULTI_INSTANCE=1` keeps the test copy from handing its
  request to a rustyfiles the user is already running. The name-history scenario points
  `RUSTYFILES_MRU_ROOT` at its own temporary HKCU key and removes the key in `finally`, so the
  user's real `OpenSavePidlMRU` history is never read or changed. Temp dirs, config dirs, picker
  processes and probe processes are cleaned up in `finally`.
- **Logs.** `dialog.log` is machine-wide and is never assumed empty or deleted. `Get-DialogLog`
  filters by a `[<pid>]` substring. Two writers share the file: the app's **DLL** (inside the
  probe) writes `show ->`, `OnOverwrite`, `SetFilter ... of N hidden` and the fallback lines, so
  those are filtered by the **probe** PID; the **picker** writes `create test failed`,
  `save target` and `navigation ... refused (navigation root ...)`, filtered by the **picker**
  PID. DLL-written lines are filtered by the probe PID; picker-written lines by the picker PID.
- **Waits.** Waits poll with `Wait-Until` (5–30 s), not fixed guesses. Short sleeps remain only where
  nothing observable exists yet (first frame drawn, a foreground that never settles, the
  absence of a log line). A wait that ends by its clock prints
  `wait: TIMEOUT <n>s for <what> (<file>:<line>)`: any such line in a passing run is a test
  bug, not a pass.
- **The picker's questions.** The suite's isolated settings use `backdrop = "solid"`, so a
  question is an overlay inside the picker, not a window of its own (over glass it is a PopUp).
  `Wait-PickerPrompt` waits for the picker log's marker (`app picker: message:`,
  `create prompt for`, `overwrite prompt for`), looks for a window of its own for only 600 ms,
  and returns the window to send keys to; tests then press the question's button instead of
  waiting out a timeout.
- **No `$pid`.** PowerShell's read-only automatic variable is never shadowed; IDs are
  `$processId`, `$pickerPid`, `$probePid`, etc.

## Coverage notes

- The `semantics` test already covers the custom-control event contract deterministically. The GUI
  scenarios keep the parts that only a real picker shows: real Tab order, pointer activation,
  the real folder listing/watch, real file names and sharing.
- `many-files.ps1` writes 20,005 empty files in its own temp folder (about 4 s) to make the
  filter cross the 20,000-name batch boundary; the scenario takes about 9 s in all. The DLL
  binds the listing's folder once and parses each child by its name there; parsing every full
  path (`SHCreateItemFromParsingName`) costs ~3 ms an item, which was 30 s for the same
  `SetFilter` pass at 10,000 names. It removes the folder in `finally`.
- The suite does not compare against Windows' own dialog through UIA and keeps no screenshots;
  the native reference is the `--native` probe's logged events and rectangles (§3 of
  `DIALOG-TESTS.md`).
- `props.ps1` keeps the collected-title, collected-number and `ApplyProperties` round trips.
  The PNG target for the title write is copied from `crates/rf-win/tests/data/look/a.png`
  (with a tiny built-in PNG fallback).
- The create-test cases live in `refusals.ps1`, which owns the ACL setup; `names.ps1` keeps the
  validation and trailing-dot rules.
- `navigation.ps1` counts `event OnFolderChange` and `event OnFolderChanging` as separate lines
  and asserts deltas, so the `--nav-root` case correctly expects no `OnFolderChanging` when
  the root refuses before the app is asked.

## Known limits

- The pointer coordinates were measured at 100 % on a 1100 x 700 logical window, scaled by DPI.
  A different window size or a future layout change moves them. `mouse.ps1` therefore scans the
  edit box's row (the band's height follows the footer's rows) and stops at the row whose click
  is logged as `OnControlActivating`; the menu's command-row point is still fixed.
- `props.ps1` assumes the collected-property field is the first Tab stop after the name box
  (i.e. the Save dialog has no file-type stop at that point). If a file-type box is present,
  Tab lands there first.
- `navigation.ps1`'s tab phase keeps its own `new_tab_opens = "folder"` settings inside the
  scenario's isolated config, so it cannot leak into the other scenarios.
- `refusals.ps1` needs `icacls` and a normal (non-elevated) account; if the deny cannot be
  applied it SKIPs rather than asserting a false failure.
