# Open / Save dialog: tests and the native reference

The wrapper has two kinds of conformance:

- **Semantics** (the COM contract): control order, state, events, live getters, the answer.
  Automated below.
- **Presentation** (where the controls appear): Windows' own layout is the reference. It is
  compared from the `--native` probe; exact pixels are not part of the contract (theme and DPI
  change them), but the structure is: text controls in a left column, other controls in a
  vertical band column, group labels at the group's top, and command-kind controls beside Open /
  Save when they are the dialog's only control or made prominent.

## 1. Unit tests

```
cargo test -p rf-dialog
```

Runs the wire-type and COM tests (identity, hook modules, event relay, WPF's OnFileOk read)
and the end-to-end `semantics` test of §2. No desktop is needed: the semantic test serves the
dialog in its own process and re-runs itself with `--pick` as the stand-in picker.

The picker's layout rules are pure functions with their own tests (`cargo test -p rf-app
control_tests`): mnemonics (`label_text`), Windows' placement rule and the panel plan
(`placement`, `panel_plan`), empty and nested groups, text-only layout, the left text column
beside panel controls, hidden controls, a prominent control leaving its group, and the strip's
Tab order (`key_stops`: visible, enabled controls in the app's order, then the file type, Open
and Cancel).

## 2. End-to-end semantics (`cargo test -p rf-dialog --test semantics`)

The real wrapper serves `FileOpenDialog` in the test process; the same test binary, started
again with `--pick <pipe>`, plays the picker over the real pipe protocol
(`tests/support/mock_picker.rs`). No GPUI window is involved. The installed registration can
be checked without another app: `control_probe --registered` gets the class from HKCU through
`CoCreateInstance`, as an app does (the default probe serves this build in-process).

Asserts, for the scripted user actions:

- the request carries every control kind in order (`request.json`), with the combo and radio
  items and their initial selections, the app's `SetCancelButtonLabel` /
  `SetFileNameLabel` words, and its `FOS_*` bits;
- changing those labels and options while open (`CancelLabel`, `FileNameLabel`, `Options`)
  arrives as updates;
- `SelectionChange` reaches `OnSelectionChange`, where `GetResults` and `GetSelectedItems` are
  1, `GetCurrentSelection`, `GetFolder` and `GetFileName` answer the selection;
- a push button click reaches `OnButtonClicked`; the app's `SetCheckButtonState`,
  `SetControlLabel`, `SetControlState` (including hiding a control), `SetControlItemState`,
  `SetControlItemText`, `SetEditBoxText`, `SetSelectedControlItem`, `AddControlItem`,
  `RemoveControlItem`, `AddPushButton` and `MakeProminent` inside the handler are visible to
  its own getters and arrive at the picker (`updates.jsonl`);
- `CheckToggled` → `OnCheckButtonToggled`, `GetCheckButtonState` read back true;
- `ItemSelected` → `OnItemSelected`: the combo and radio read back the item they keep; a menu
  keeps no selection. An `EnableOpenDropDown` list is the split Open / Save button: picking an
  item sets the selection the app reads in `GetSelectedControlItem` (so `OnFileOk` can read it),
  and Windows raises no `OnItemSelected` for it;
- `ControlActivating` → `OnControlActivating`: an edit box says it when its field takes the
  keyboard, a menu says it when it is about to open, and the split Open / Save button says it
  when its arrow opens the list (Windows' own dialog raises it for an `AddMenu` control as its
  menu opens, before the item's event; see §4). The menu path is checked from the keyboard and
  from the pointer: a Tab into the edit box and Space on the menu in `tools/dialog-smoke/keyboard.ps1`,
  a click into the edit box and a click on the menu in `tools/dialog-smoke/mouse.ps1` (ids 14
  and 15); the split arrow is checked from the keyboard (`keyboard.ps1`, id 16);
- `FilterCheck` → the app's `IShellItemFilter::IncludeItem` for a finished folder listing;
  the paths it answers `S_FALSE` for come back as `FilterAnswer` and leave the picker's list
  (checked with `control_probe --hide-all` and `tools/dialog-smoke/filter.ps1`). A `SetFilter` while the
  dialog is open filters the listing on screen at once, and a name the watcher adds later is put
  to the filter too (checked with `control_probe --filter-on-button` and `tools/dialog-smoke/filter.ps1`:
  `of 2 hidden`, then a new file and `of 3 hidden`). A folder with more names than one frame
  carries is asked in batches of at most 20,000 names and 8 MB of path text
  (`tools/dialog-smoke/many-files.ps1`: 20,005 names arrive as
  `20000 of 20000 hidden` and then `5 of 5 hidden`; the DLL binds the listing's folder once and
  parses each child by its name there — parsing every full path from the desktop down took ~3 ms
  an item, 30 s for 10,000 and a minute for 20,000 — so the pass takes under a second);
- a control added while the dialog is open is drawn at once; an `AddEditBox`'s initial text
  follows in a `Text` update (asserted by the semantics test's `AddControl`/`Text` updates; the
  drawing is checked with `control_probe --add-edit`);
- `FolderChanging` → `OnFolderChanging` **before** the picker moves; `S_FALSE` from the app
  answers `FolderChangingAnswer { allow: false }` and the view stays (checked end to end with
  `control_probe --deny-nav` and `tools/dialog-smoke/navigation.ps1`);
- the dialog's keyboard (see §4): Tab from the name box into the app's controls, Space / Enter
  on a push button, a check box, a radio list, a combo box and the plain Open / Save button, the
  arrows in a radio list and a combo box, Space / Enter or an arrow opening a menu and a combo
  box (their lists then take the arrows and Enter), Tab into an edit box, and Cancel from the
  strip. The split `EnableOpenDropDown` button is one Tab stop, as Windows' Open button: Space /
  Enter opens the dialog, Down opens its list, and choosing an item opens the dialog with that
  selection (checked with `tools/dialog-smoke/keyboard.ps1`: `OnButtonClicked`,
  `OnCheckButtonToggled`, `OnItemSelected` for the radio list, the menu and the combo box,
  `OnControlActivating` for the menu and the split list, no `OnItemSelected` for the split list,
  `GetSelectedControlItem` reads the chosen item, then `Show` answers `ERROR_CANCELLED`);
- opening the dialog tells the app's sinks Windows' opening sequence: `OnTypeChange` when the
  dialog has a file type list, then `OnFolderChanging` for the starting folder, `OnFolderChange`,
  and `OnSelectionChange` with no selection. A handler may veto the starting folder with
  `S_FALSE`; `Show` then answers `ERROR_CANCELLED` and no picker appears. The setter calls a
  handler makes — the file name, type index, default extension, options, labels, places,
  navigation root, filter, control states, even adding controls — are part of the request,
  which is built after these events, and the controls are sent again once the update pipe
  connects. The semantics test checks the order, the veto, a dialog with no type list (no
  `OnTypeChange`), and those setters from an opening handler;
- an `IFileDialogCustomize` setter for a control that has not been added still answers the
  error Windows' dialog gives (`E_INVALIDARG`, or `E_NOTIMPL` for `RemoveAllControlItems`) and
  leaves no state behind; the wrapper does not invent a pending control. Adding the same id
  twice answers `E_UNEXPECTED`, and the first control keeps its label and items. The probe's
  `--pre-add` mode prints the native answers;
- `AddPlace` before Show puts the app's folders in the picker's sidebar: at the top for
  `FDAP_TOP` and under the Recycle Bin for `FDAP_BOTTOM` (checked with
  `control_probe --add-place-top=… --add-place-bottom=…`: `TopPlace` under Home,
  `BottomPlace` above Settings); places added while the dialog is open arrive as
  `PickUpdate::Places`;
- `SetClientGuid` / `ClearClientData`: with a GUID the dialog's remembered folder is kept under
  `guid:<the GUID>` instead of the app's name (the unit test
  `a_client_guid_keeps_a_dialogs_state_on_its_own`), and `ClearClientData` forgets it when the
  picker opens. Both fields reach the picker (`the_apps_places_and_navigation_root_reach_the_picker`
  round-trips them; an old request defaults to none);
- `SetNavigationRoot` keeps navigation inside the root: Up on a folder inside it moves, Up above
  it is refused and the view stays (checked with `tools/dialog-smoke/navigation.ps1`; the DLL log says
  `navigation to … refused (navigation root …)`). The list, the sidebar, the path bar, Up, Back
  / Forward, a tab switch and the extra tabs a dialog opens with all obey it (extra tabs outside
  the root are not opened, and switching to one is refused);
- `FolderChange` → `OnFolderChange`, whose `GetFolder` is the new folder;
- `OverwriteCheck` / `ShareViolationCheck` → `OnOverwrite` / `OnShareViolation`, whose
  `FDE_*` answers come back as `OverwriteAnswer` / `ShareViolationAnswer`
  (`accept`/`refuse`/`default`). Checked with `control_probe --save --name=…` and
  `tools/dialog-smoke/save-flow.ps1`: `C:\Windows\win.ini` (the probe refuses) keeps the dialog open,
  `C:\Windows\explorer.exe` (the probe accepts) answers it and closes. The share side is
  checked with a genuinely held file (`tools/dialog-smoke/share.ps1`): a handle holds `notepad.exe` without
  sharing it, the folder opens through `control_probe --folder=… --share-aware`, Enter on the
  file makes the picker ask `OnShareViolation`, and the probe's `ACCEPT` answers it (`Show` ->
  Ok). Windows asks only under `FOS_SHAREAWARE`: measured with `--native`, a held `notepad.exe`
  without the bit produced no `OnShareViolation` and the native "file is in use" message box;
  with `--share-aware` it raised the event and the probe's `ACCEPT` returned the file. A **Save**
  does not ask it, and Windows' own Save dialog does not either: measured with a genuinely held
  `notepad.exe`, the native dialog raised `OnOverwrite` only, and did so before `OnFileOk`
  (measured with `--native --save`, event text on the probe's output); the picker asks them in
  the same order;
- `SetCollectedProperties` (`System.Title` in the check): the Save dialog shows a label and a
  field for each property, under the file type (as Windows' Save dialog places it), filled with
  the value the app gave with `SetProperties`; what the user types comes back in
  `GetProperties`, over the app's values.
  The field's text is turned back into the property's own `VARTYPE` by the property system's
  canonical coercion (`PSCoerceToCanonicalValue`, the call its own property field uses: a
  number stays a number, a date text a `FILETIME`, a `;`-separated list a
  `VT_VECTOR | VT_LPWSTR`); the types the property system reads and writes as text are
  collected, a binary blob is not (it has no text form for the field). The unit test covers
  `System.Rating` → `VT_UI4`,
  `System.Keywords` with "a; b" → two values and with "a, b" → one (the property system's list
  separator is `;`, not `,`), and `System.Photo.DateTaken` → `VT_FILETIME` from a date text.
  Checked with `tools/dialog-smoke/props.ps1`: Windows' own dialog and the picker both answer
  `collected: 1, title=Ok("FromTheApp")` for a preset title, a value typed into the picker's
  field comes back as `Ok("TypedByUIA")`, and a number typed into a collected `System.Rating`
  (`VT_UI4`) comes back as `Ok("5")`. `fAppendDefault` is not applied: measured on Windows 11
  26H2, it added nothing for `.txt`, `.png`, `.pdf` or `.docx` (the count from `GetProperties`
  was the same with and without it);
- `IFileSaveDialog::ApplyProperties` after the answer is applied to the picked item: the app's
  property store is copied onto it and committed (checked with `tools/dialog-smoke/props.ps1`: a title
  set on a PNG and read back through the shell's property system; Windows' own dialog, never
  shown, answers `S_OK` but writes nothing, so the wrapper does it itself when the picker
  answered). A property the file's handler cannot write (a title on a plain `.txt`) is the
  handler's error, as in Windows' dialog;
- `FOS_CREATEPROMPT`: a Save answers a name that does not exist only after the question
  (`tools/dialog-smoke/save-flow.ps1`: Enter on Create answers the dialog and leaves the file for the app
  to create — Windows' dialog does not create it either; Escape closes the question without
  answering, and the dialog stays open). The app's `OnFileOk` is asked **before** the question,
  as Windows' dialog asks it: the picker sends `FileOkCheck`, the DLL answers `FileOkAnswer`, and
  the answer's `file_ok` keeps the DLL from asking `OnFileOk` a second time. The pick's folder is
  told before that early ask, as issue 1107 requires (a Qt 6 app reads its `currentFolder` only
  from `OnFolderChanging`); with `file_ok` the ask at the end of `Show` is skipped, so no folder
  event comes after the app has already read one
  (`tools/dialog-smoke/create-order.ps1`: a probe that refuses in `OnFileOk` with `--refuse-ok`
  keeps the dialog open and no create question is shown);
- `FOS_SHAREAWARE`: a file held open elsewhere is put to `OnShareViolation`
  (`tools/dialog-smoke/share.ps1`: the genuinely held `notepad.exe`, the probe's `ACCEPT` answers
  it). Without the bit the app is not asked: the picker shows its own "file is in use" message
  and stays open, as Windows' dialog does (measured with `--native`: no event, the native
  message box). A `DEFAULT` answer under the bit shows the same message;
- `FOS_FORCESHOWHIDDEN`: hidden and system files are listed whatever the picker's own setting
  says (`tools/dialog-smoke/hidden.ps1`: the hidden file is picked with the bit and is not in
  the list without it). `FOS_FORCEPREVIEWPANEON` starts the preview pane open even when the
  picker's `picker_preview_open` is false, and `FOS_HIDEPINNEDPLACES` leaves the user's pinned
  folders out of the dialog's sidebar; both are presentation checks (an isolated
  `picker_preview_open = false` for the pane);
- the name box's own check, unless `FOS_NOVALIDATE`: the characters a Windows name cannot
  hold, the names the system keeps (`CON`, `LPT1`, …) and a name over 255 units keep the
  dialog open in Save and in Open (`tools/dialog-smoke/names.ps1`). An Open name that is not
  there, and a Save name whose folder is not there, keep the dialog open with the message
  (`names.ps1`, with `FOS_FILEMUSTEXIST` / `FOS_PATHMUSTEXIST`). Windows drops what a name
  ends in ("dot.txt." answers `…\dot.txt`; an Open opens `a.txt`), takes a path typed there
  (`sub\file.txt` answers `…\sub\file.txt`), and a wildcard typed there filters the list: the
  matching files stay, the folders stay, and the dialog stays open (`tools/dialog-smoke/wildcard.ps1`:
  `*.md` leaves only `note.md`, which the list's first row then picks; Windows' own dialog,
  measured the same way, also keeps its folders and stays open). The wildcard stays while the
  name box keeps its text: walking into a folder leaves the filter on its files too (measured on
  Windows' dialog; `tools/dialog-smoke/wildcard.ps1` walks into a folder where the matching name
  would not be the first row without it). The messages and the reserved-name question follow
  Windows' own dialog's wording; the suite checks the dialog's behavior, not the exact text;
- a `.lnk` chosen in an Open dialog is answered as its target, as Windows' dialog does, unless
  `FOS_NODEREFERENCELINKS` says to return the link itself; a link to a folder is walked into and
  the dialog stays; in a multi answer a folder link is left out, as Windows leaves it out
  (`tools/dialog-smoke/shortcut.ps1`: a link to `target.txt` answers `target.txt`, a link to a
  folder keeps the dialog open, a folder link quoted with a file answers the file alone, and with
  the bit the `.lnk` path itself is answered; native measured the multi case as
  `results: 1 [file.txt]`). `FOS_STRICTFILETYPES` and `FOS_NOREADONLYRETURN` look at the
  resolved target (`tools/dialog-smoke/shortcut-options.ps1`: a matching writable `target.txt`
  answers, a `picture.png` target under a `*.txt` filter and a read-only target keep the dialog
  open);
- the Save dialog tests that a new name can be created there, unless `FOS_NOTESTFILECREATE`:
  a folder the user cannot write to (`C:\Windows\System32`) keeps the dialog open, and with
  the bit the same name is answered (`tools/dialog-smoke/names.ps1`). The test's file is created
  and removed at once, so a name that did not exist still does not;
- `TypeChange` → `OnTypeChange`, `GetFileTypeIndex` 2;
- after OK: the edit box's text, check state, combo and radio selections, and `GetFileName`;
  `OnFileOk` sees `C:\Windows\notepad.exe`;
- while the dialog is open, `SetTitle`, `SetOkButtonLabel`, `SetFileName`, `SetFileTypes`,
  `SetFileTypeIndex` and `SetDefaultExtension` arrive as updates (the semantics test asserts
  each frame that the real dialog accepts; `SetFileTypes` is delegated first and a refusal is
  passed on unchanged, with no update). `SetFileName` fills the picker's name box,
  `SetFileTypeIndex` switches the listing's pattern, and the title and Open / Save button are
  redrawn. `tools/dialog-smoke/runtime-updates.ps1` presses an app button whose handler calls
  all of them (with a file-type list): it checks the window title, the picker's OK label and
  filter index in its log, and that Save answers `runtime-name.txt`;
- `Close` from an opening handler stops the opening sequence and makes `Show` answer the
  HRESULT the app gave `Close` (the semantics test closes from `OnFolderChange` and sees
  `ERROR_CANCELLED`, with no `OnSelectionChange` after it). `Close` while the picker is up is
  sent over the update pipe; the picker closes as cancelled and `Show` returns the stored
  HRESULT (`tools/dialog-smoke/runtime-updates.ps1` presses a button whose handler calls
  `Close` and checks that answer);
- a second Show on the same object starts with no answer from the first: it opens in its own
  folder and does not read the first result through `GetFolder` / `GetResult` (the semantics
  test Shows the same object twice and counts both opening folders);
- a folder dialog (`control_probe --pick-folder`) answers the selected folder (`tools/dialog-smoke/multi.ps1`:
  `GetResult` is `…\SubFolder`), and a multi-select dialog (`--multi`) answers every file Ctrl+A
  selected (`tools/dialog-smoke/multi.ps1`: the DLL logs `picked 3 item(s)`; `OnSelectionChange` names all
  three). The two together with a filter (`--multi --hide=b.txt`, `tools/dialog-smoke/multi.ps1`): the filter
  hides `b.txt` (`1 of 3 hidden`), Ctrl+A selects `a.txt` and `c.txt` only, and Open answers
  those two (`picked 2 item(s)`; `b.txt` never appears in the selection);
- an old DLL and a new picker (and the other way round) speak the same wire format: the fields
  added to the wire type are additive (`old_and_new_pairs_speak_the_same_wire_format`: an
  old request decodes with `live_events`/`has_filter` false and no places or root; an old
  picker's request struct ignores the new fields). No older binary was available to run a real
  pair matrix; this is the format guarantee the picker relies on;
- two dialogs at once: two apps asking together each get a picker of their own and each answer
  goes to the app that asked (`tools/dialog-smoke/edge-cases.ps1`: Enter in each save box answers
  `A\one.txt` to the first and `B\two.txt` to the second);
- the app ends while its dialog is open (its process is killed, so both of the DLL's pipes
  close): the dialog closes with it, as Windows' dialog in the caller's process would, instead
  of holding a window no one can answer (`tools/dialog-smoke/edge-cases.ps1`: the picker process is gone
  after the host is killed; `dialog.log` says `the app ended; the dialog closes`);
- a Save is refused where Windows refuses it (`tools/dialog-smoke/refusals.ps1`): a folder the user
  cannot write to keeps the dialog open with the create-test message, and once the folder is
  writable the same name answers; an existing read-only file gets the same "already exists,
  replace?" question Windows' own dialog asks (`ro.txt 已存在。要替换它吗?`), and yes answers the
  file; a name over 255 characters keeps the dialog open with the length message.

Fallbacks (`tools/dialog-smoke/fallback.ps1`): with no `rustyfiles.exe` beside the wrapper (the probe run
from an empty folder) and with `RUSTYFILES_DIALOG_OFF`, `Show` puts Windows' own dialog on
screen; closing it answers `ERROR_CANCELLED`, and the DLL logs `no answer from rustyfiles` /
`RUSTYFILES_DIALOG_OFF`. The opening events are sent only after the picker is reached, so these
startup fallbacks show the app one round of them (the smoke counts the folder changes). A
picker killed while its dialog is open is the same fallback: its opening events were already
sent, so the real dialog's own opening round is suppressed (the smoke counts one round).

The `tools/dialog-smoke/*.ps1` names above are the desktop harness. Build first:

```
cargo build --profile fast -p rf-app --bin rustyfiles -p rf-dialog --examples
powershell -NoProfile -File tools\dialog-smoke\run.ps1 -Profile fast
```

The runner selects one or more scenarios with `-Only keyboard,mouse` and prints PASS / FAIL /
SKIP for each. A scenario waits for one of the picker's own questions through the picker log
(`app picker: message:`, `create prompt for`, `overwrite prompt for`) and presses the question's
button; the solid test backdrop draws them as overlays, not windows. Pointer and Alt tests need
an interactive desktop and SKIP when there is none;
the keyboard-posted ones need a picker window but no pointer. Every scenario uses an isolated
`RUSTYFILES_CONFIG_DIR` and `RUSTYFILES_MULTI_INSTANCE=1`, so it opens its own picker rather
than handing the request to a running rustyfiles. The scripts create their own temporary
folders and processes and remove them on the way out; nothing is written outside `%TEMP%` and
`%LOCALAPPDATA%\rustyfiles\dialog.log`. Screenshots are not produced or stored.

## 3. Native layout reference

```
target\release\examples\control_probe.exe --native
```

shows Windows' own dialog with one control of every kind. `--pre-add` prints what Windows'
dialog answers for `IFileDialogCustomize` setters whose control or item does not exist yet
(and the getters after the control is added), then exits without showing a dialog; it is the
reference for the wrapper's same calls.

Windows' opening event order, measured with `control_probe --native --text-type` (the probe's
sink prints each event; the dialog is then closed with `WM_CLOSE`):

```
event OnTypeChange
event OnFolderChanging
event OnFolderChange
event OnSelectionChange name="default.txt" results=0
```

Without `SetFileTypes` the first line is absent. The wrapper sends the same four in that order
(`--text-type` plus a name, and a second dialog with no type list; see §2). A sink that answers
`S_FALSE` from the opening `OnFolderChanging` makes Windows' dialog close without appearing and
`Show` answer `ERROR_CANCELLED`; the wrapper does the same. `IOleWindow::GetWindow` during the
opening events answers the app's owner window; once the picker's window exists it answers that
window, which belongs to another process; see §5. Enumerate the child windows to get the
reference rectangles (PowerShell, one level deep):

```powershell
# while the --native dialog is open
Add-Type ... EnumChildWindows / GetWindowRect / GetWindowText / GetClassName
# (a reference measurement only; the rectangles are recorded below)
```

Measured on Windows 11 26H2 (100 %):

| control | rectangle |
| --- | --- |
| AddText | left text column, 160 wide, wrapped |
| push button | control column, 135 × 26 |
| check | 135 × 20 |
| combo | 135 × 25 |
| radio list | 135 × 43 (two 20-px rows, vertical) |
| edit | 135 × 26 |
| menu | 135 × 23 |
| separator | 135 × 1 |
| group label | top of the control column |

The picker's constants (`picker.rs`: `TEXT_COL_W`, `CTRL_COL_W`, `H_*`) are these numbers.

`control_probe` is a per-monitor DPI aware process (`SetProcessDpiAwarenessContext`, PMv2), as a
modern app is. The table is at 96 DPI; on a 150 % desktop the probe's rectangles are 1.5× those
numbers and the dialog is drawn at the real scale. Without that call Windows treats the probe as
DPI-unaware and stretches the whole dialog from 96 DPI, so everything on it is blurry — that is
the virtualization Windows applies to the process, not to the dialog or the wrapper.
`--dpi-unaware` takes that older path on purpose; §7 reproduces an old app with it.

Windows' placement rule, measured with the `--only=a[,b]` probe modes (one control or a chosen
pair, `--no-group` / `--force-group` for the group variants):

- a push button, check box, combo box or menu is put in the command area beside Open / Save
  (88 × 26, 150 × 20, 150 × 25, 84 × 23 at 100 %) **only when it is the dialog's single visible
  control**. A visual group does not change that: a group with one such control keeps that
  control (and its label, left of it) in the command row.
- with a second visible control, every push button, check box, combo box, menu, text, edit box
  and radio list stays in the band above the file name, whether or not a group is used. A
  separator counts as a control for this decision.
- `MakeProminent` moves any of those four command kinds beside Open / Save at any count, also
  from inside a group.
- an `EnableOpenDropDown` list does **not** count toward the one-control rule and is not a
  command-area control of its own: it is Windows' split Open / Save button. A push button +
  drop-down pair keeps the push button in the command row and draws the items on the Open
  button; a drop-down alone leaves the action row with the split Open / Save button and Cancel.
- **text controls alone** are placed side by side (135-wide cells); beside other controls they
  form the left text column;
- a visual group with **no controls in it** shows no label at all (the native rect there is
  0 × 0).

The picker implements exactly this in `picker.rs`: `lone_band_control` counts the visible
controls that are neither group markers nor `EnableOpenDropDown`; `placement` sends a
push/check/combo/menu to the command area when it is that lone control or `MakeProminent`;
`command_controls` draws a lone group's label left of its command control when the group has no
band row and skips the `EnableOpenDropDown` control; `split_ok_button` draws that control as the
Open / Save button in the action row (left part primary, arrow opens the items).

Nested visual groups are not part of Windows' contract: `StartVisualGroup` inside another
returns `E_UNEXPECTED` (`0x8000FFFF`) from Windows' own dialog, checked with
`control_probe --native --nested-groups` (the log says `nested group: Error ...`). The wrapper
passes that refusal on to the app, as Windows does. The picker still draws nested markers flat
(one label after another) if a request ever carries them; there is no native layout to match.

Command-area controls take the picker's own action row size (36 high; buttons at least 104
wide, the combo 180, the check a 150 px slot) so they line up with Open / Cancel; the split
Open / Save button uses the same 36-high action-row shape with a separate 28 px arrow. The
native dialog's command buttons are 26 high, but copying that would break rustyfiles' own row.
The structure and position follow Windows; the skin and the action row's height follow
rustyfiles. Without collected property fields the file-type row and the action buttons share
the bottom row, so their bottoms line up; with fields the type row stays above them and the
buttons below, as Windows' Save dialog places them.

The control kinds keep Windows' own shapes: `AddComboBox` is the bordered field;
`AddMenu` is a borderless menu button (its label and a down chevron, no field frame); an
`EnableOpenDropDown` list is a split button in the Open / Save position (label, separator and
a down chevron; the left part opens the dialog, the arrow opens the list). The difference is
not only the frame:

| API | What it is | Selection | Events |
| --- | --- | --- | --- |
| `AddComboBox` | a bordered field of its own in the band / command row | kept (`GetSelectedControlItem`) | `OnItemSelected` when a choice is made |
| `AddMenu` | a borderless menu button | none | `OnControlActivating` as it opens; `OnItemSelected` for the picked item |
| `EnableOpenDropDown` | the Open / Save button itself, split into primary action + arrow | kept (`GetSelectedControlItem`, read in `OnFileOk`) | `OnControlActivating` as the arrow opens; **no** `OnItemSelected`; the pick answers the dialog |

One deliberate exception: a check box
is a chip in rustyfiles' own style (the speed test's choices in Settings) — a rounded pill with
the label, tinted with an accent border and a check mark when on, instead of Windows' 13 px
square. The `--checked` probe mode shows the on state. Compare with:

```
target\release\examples\control_probe.exe          # rustyfiles' picker
```

for the same control set, at the same DPI; check the order, the two columns, the vertical
radio list, the control width, the group label and the command-area placement.

## 4. The dialog's keyboard

The picker moves the keyboard as Windows' own dialog does for the app's controls:

- **Tab / Shift+Tab**: the list, the name box, then the app's controls in the app's order
  (visible and enabled ones only), the file type, the collected property fields, Open and
  Cancel, then back to the list. An `EnableOpenDropDown` control is the Open / Save stop, not a
  separate stop before it.
- **Space / Enter** on a highlighted stop: presses a push button, toggles a check box, reports
  a radio list's or combo box's choice (`OnItemSelected`), reports a menu's highlighted item
  (the app is told `OnControlActivating` for it first, as Windows' dialog says when the menu
  opens), performs the split Open / Save button's primary action, or gives an edit box the
  keyboard.
- **Arrows**: a radio list's and a combo box's choice follows the arrows (as their clicks do);
  a menu's highlight moves, the button showing its item; Down on the split Open / Save button
  opens its item list; left/up and right/down step the file type.
- **Alt + the letter a label marks** (`AddPushButton(id, "&Open")`): presses a push button,
  toggles a check box, or gives a radio list, a combo box, a menu or an edit box the keyboard.
  The first shown, enabled control with that letter wins; `&&` is a literal ampersand, not a
  mnemonic. A letter on an `AddText` line, or on Open / Cancel, is not taken.
- **Escape** cancels from the strip, the name box and the app's edit boxes; in the file list it
  is the list's (`FolderEvent::Escape`).
- **Enter** in the name box or an app edit box is Open / Save. Alt+O / Alt+S / Alt+N are the
  window's own dialog keys.
- **Alt+Down / F4** on the name box opens its history, as Windows' name combo does: the per-file
  type list Windows keeps under `OpenSavePidlMRU` (the arrow at the box's right opens the same
  list). Choosing an entry puts its path in the box; it does not navigate to the entry's folder
  (measured: an entry from another folder fills its full path). The list is the per-extension
  key's own: a specific file type does not merge the all-files (`*`) list. A compound type
  (`*.tar.gz`) uses its last extension (`gz`). Only one answered file is written back, to the
  all-files (`*`) list and to the key for the file's extension, which is what Windows' dialog
  does even when the chosen type was a different one (measured: a `*.txt` Save of `a.bin`
  writes `*` and `bin`); a Save name that does not exist yet is written too, a folder picker
  writes nothing, an Open answer that is a folder (the app takes folders) is not a file name
  and is not written, and several files answered at once are not written. Each list keeps the
  native 20 names. The history list has no search box; Windows' name combo has none. The smoke
  scenario `name-history.ps1` seeds its own registry key, checks both the arrow and Alt+Down,
  deletes the seeded file, answers the name with Save, and checks that both lists were written;
  the `dialog_mru` unit tests check both keys, the missing Save name and the 20-name cap, and
  the picker's `answer_joins_history` test checks the single-answer rule.

The keys are taken by a window keystroke interceptor before any key binding: Tab and the arrows
are bound by the window otherwise, and a binding would consume them before the dialog's element
saw them. While one of the dialog's own questions is up (the replace or create question, or a
message), the interceptor leaves the keys alone: Escape closes the question, not the pick. The
file type changes with the arrows, it does not open its popup from the keyboard (the chosen
type is the same). A menu opens its list from the keyboard: Space / Enter or an arrow on the
control opens the same select-box popup a click opens (`select_box::KeyOpener`, kept by control
id from the last draw), the arrows move in it, Enter picks the item and Escape closes it;
`OnControlActivating` is told as the list opens. The split Open / Save button opens its list
with Down (Space / Enter is its primary action); choosing an item sets the selection and
answers the dialog, and the app is told `OnControlActivating` as the list opens but no
`OnItemSelected`. The keyboard smoke checks this: Space on the menu, Down and Enter in its
popup, Down on the split Open button and Down + Enter in its list, and Space on a combo box
opening its list too (the arrows still change a combo box's
choice while its list is closed) (`tools/dialog-smoke/keyboard.ps1`).

## 5. Known deviations and open edges

- 32-bit apps keep Windows' dialog: the registration is per-user and only under the 64-bit
  `Software\Classes\CLSID` view. The x86 `rustyfiles_dialog.dll` builds and its in-process
  semantics match, but the app does not register or package it under `WOW6432Node` yet.
- ACL denial, a disconnected network, a cloud placeholder and a special device have no picker
  check of their own: Windows' dialog defines no separate behavior for them. When
  `FOS_FILEMUSTEXIST` / `FOS_PATHMUSTEXIST` / `FOS_FORCEFILESYSTEM` happens to catch one, the
  generic message above is shown; otherwise the path is returned and the app's own open/save
  handles it. This is intentional, not a missing feature.
- `SetFolder` and `SetDefaultFolder` after `Show` has started are accepted by Windows but do
  not change the folder on screen (`GetFolder` still names the open folder); the wrapper keeps
  the new value for the next Show and leaves the live getters alone. `SetSaveAsItem` and
  `SetOptions` are refused with `E_UNEXPECTED`; the wrapper returns that error and changes no
  state and sends no picker update. `SetCollectedProperties` and `SetProperties` are accepted
  and affect the next Show, not the open picker. `SetFileTypes` is delegated first; Windows
  decides whether to accept it and a failure is passed on unchanged. `SetClientGuid` /
  `ClearClientData` affect the next open. The semantics test covers these measured results.
- Fallbacks send the opening events once. A picker that cannot start is preflighted before
  them; a picker that dies after them, or a user who chooses Windows' dialog, gets Windows'
  own opening round suppressed at the relay. `fallback.ps1` counts the folder events in both
  the startup and the mid-run crash cases.
- The name history's list layout and selection rule are not measured against Windows on an
  interactive desktop: the picker labels an entry with its stored path and puts that path in
  the name box. Whether Windows navigates to an entry's folder or only fills the box is still
  open; the registry layout, the keys written, the missing Save name, the 20-name cap and the
  first/last extension are measured (see §4). A search box appears when the list is long;
  native has none.
- `IOleWindow::GetWindow` now answers the picker's own HWND once the picker has reported it
  (`PickEvent::Window`); before that — during the opening events, and on the fallback path — it
  answers the app's owner window (or null when `Show` was given no owner). The picker's window
  belongs to another process, so an app that uses it as a parent or inspects its child controls
  sees a different window than Windows' in-process dialog; WPF's `OnFileOk` path still works.
  The request carries `window_events`, so an old DLL never receives an event variant it cannot
  decode and an old picker sends none.
- Windows' "Hide folders" / "Browse folders" switch is in its Save dialog, plain or with the
  app's controls; a plain Open dialog does not have it (both measured with `--native`). The
  picker keeps that implementation — the switch, the session's `folders_visible`, and the
  collapsed workspace layout that leaves the address bar, name, type and the app's controls
  while hiding the navigation pane and file list — but **does not enable it**:
  `picker::BROWSE_FOLDERS_ENABLED` is false. Windows' `FOS_DEFAULTNOMINIMODE` is not supported
  as of Windows 7, and the second dialog geometry is not worth the extra state. The code is
  retained deliberately for a possible future enable; it is not dead code to delete.
- The opening `folder_label` probe asks the app's `OnSelectionChange` twice with synthetic
  folder/file selections; Windows' dialog does not send those probes. They are kept for apps
  such as the JetBrains runtime that rename the OK button for a folder. The initial
  `OnFolderChanging` is sent once when the app refuses the starting folder (Windows has been
  seen to call it several times — four in one measured start). These are recorded event
  deviations, not picker behavior. Typing in the name box sends the picker's internal
  `FileName` update and no `OnSelectionChange`; Windows' own dialog was measured the same way
  (keys typed into its name box, no `OnSelectionChange`), so nothing is missing there.
- A shell folder (`Location::Shell`: an MTP phone, Network) answers its items to the app by
  their desktop-absolute parsing name; the DLL turns those back with
  `SHCreateItemFromParsingName` for `GetResults`, `GetCurrentSelection` and `GetFolder`. When
  the shell does not parse its own name back (a phone's storage and files), the DLL walks down
  from the nearest parent that does. `SetFolder` / `SetDefaultFolder` keep that parsing name,
  so a dialog the app starts on a phone opens there. `GetFolder` answers This PC for Home and
  the Recycle Bin's CLSID for the bin. `GetFileName` after the answer is the item's display
  name (`.dontedit_v1`), not the last segment of its parsing name (an internal `{GUID}`).
  A Save at an MTP **device root** (no storage chosen) keeps Windows' “Cannot save here.
  Please choose another location.”; inside the storage (its root or any folder below it) the
  picker intentionally goes further than Windows, which refuses every MTP location: it makes
  an empty file through the shell's copy engine (portable-device providers do not all support
  `IFileOperation::NewItem`), waits for the provider to list it, and answers that shell item.
  Folder changes into, out of and between shell folders ask `OnFolderChanging` /
  `OnFolderChange` with the parsing name, as path changes do, and `SetNavigationRoot`
  restricts shell folders the same way (the parsing name must be the root or under it).
  Selecting a folder row walks into that namespace item, not into a path made from its name;
  a name typed in the name box is resolved against the shell folder's own listing (a relative
  `DCIM\IMG_0001.jpg` through the shell's enumerations); a non-file-system file answered by a
  double click or Enter is the pick, by its parsing name. A non-filesystem item has no
  file-system path to stat: `FOS_FILEMUSTEXIST` and `FOS_NOREADONLYRETURN` leave it out, while
  `FOS_FORCEFILESYSTEM` refuses it. `FOS_STRICTFILETYPES` looks at the listing's shown name
  (a phone photo under a `*.png` filter is refused), not at the last segment of its parsing
  name. `tools/dialog-smoke/phone-options.ps1` covers a matching and a mismatching type, the
  force-filesystem refusal, a storage `SetNavigationRoot` (a child folder opens, Up above the
  storage is refused), a relative path typed in the name box, and Save at the device root and
  inside the storage; `phone-multi.ps1` checks Ctrl+A against the shell's file count (folders
  are left out) and one answered phone file's display name and shell item; `phone-pin.ps1`
  checks that the next dialog for the same app starts at the storage even when the app asks for
  `C:\Windows`.
- `OnFolderChanging` is asked for folder changes through the folder view (the list, the
  sidebar, the path bar, Up), for Back / Forward and the history buttons' jumps, and for a tab
  switch to a tab showing another folder. Back is checked with `tools/dialog-smoke/navigation.ps1` (Up is allowed,
  Back is refused and the view stays); the tab switch is checked with `tools/dialog-smoke/navigation.ps1`: the
  test copy opens on A, its `+` opens a tab on B (the isolated settings say so), the app allows
  that first change, and the click back on A asks again and is refused — the dialog stays on B,
  so a Save answers `B\out.txt`. A tab switch that keeps the same folder is not a folder
  change and is not asked. The pick itself is told as a folder change too, before the last
  `OnFileOk` (issue 1107: a file tells the folder it is in, a folder pick tells itself); when
  the create question's early `OnFileOk` already had it, the end of `Show` does not tell it
  again.
- The answers come over the update pipe. If it ends (the app, with the DLL in it, is gone),
  the dialog closes with it rather than staying on the question: Windows' dialog lives in the
  caller's process and would have gone too (see the host-exit case in §2).
- `AddPlace` shows the places the picker can open (filesystem folders). A non-filesystem shell
  place (Quick Access, a library, a Control Panel item) is omitted from the picker's sidebar:
  the real dialog object still has it, but the picker is what the user sees, so that place
  cannot be reached from it. `SetNavigationRoot` keeps a non-filesystem root's parsing name
  and gates shell folders by it (the parsing name must be the root or under it); a path root
  refuses shell folders. The navigation root is checked for the folder view, Back / Forward,
  history jumps and tab switches. (The alternative — handing such an app to Windows' dialog so
  the place/root is honored — is not done; it would turn the feature off for those apps.)
- The dialog's sidebar now follows Windows' navigation pane for the places this picker cannot
  answer directly: the Recycle Bin row, tags, non-file-system pinned folders, non-file-system
  cloud places and non-file-system `AddPlace` entries are hidden. File-system pinned folders,
  OneDrive/WSL, drives, libraries, network shares and devices stay. The Recycle Bin can still be
  reached through the address bar or `SetFolder`, as Windows' dialog can; selecting a deleted
  item answers its original path (measured against Windows' dialog: the item's `GetResult` was
  `C:\Program Files\...\pycharm64.exe`, not the `$Recycle.Bin` path). A non-file-system
  answer reached another way is still handed back when `FOS_FORCEFILESYSTEM` is off, and refused
  with it on, as before.
- On Home, a recent file opened in a dialog is answered (`FolderEvent::Picked`), not opened in
  another app; a folder is walked into as everywhere else, and the file manager outside a dialog
  still opens the file.
- `SetCollectedProperties`'s `fAppendDefault` is not applied: Windows does not document how the
  dialog obtains the file type's default property list, and no public API returns it (the
  per-extension `SetDefaultsFor` registry values are default *values*, not the list). Measured on
  Windows 11 26H2, it appended nothing for `.txt`, `.png`, `.pdf` or `.docx` (the same
  `GetProperties` count with and without it). A type whose internal default list is non-empty
  would not get those fields. A text the property system cannot read as the property's type (an
  empty date, say) is left out, and the app's own value stays.
- UI Automation is not implemented yet. (The dialog's keyboard, Alt mnemonics included, is in
  §4.) The Alt mnemonic smoke (`tools/dialog-smoke/mnemonic.ps1`) passes end to end: it puts Alt into the
  picker's keyboard state (attaching to its thread; `keybd_event` otherwise), then Alt+P
  presses the button, Alt+T toggles the check box, and Alt+Z does nothing. The check box's
  handler must end its `controls` borrow before it acts: taking `controls.borrow_mut()` while
  the lookup holds a read borrow panics on Alt+T, so `picker_key` drops the borrow first. The
  UIA gap is the whole app's, not only the picker's:
  GPUI's Windows backend already carries AccessKit (`WM_GETOBJECT`, a tree each frame), but no
  rustyfiles element is given a role or a label, so a screen reader finds a window with almost
  nothing in it (a local UIA probe: the picker's tree is the window and the name box; the file
  manager's is the window alone). Closing it means marking the shared components.
- `MakeProminent` is placed beside Open / Save for push buttons, check boxes, combo boxes and
  menus, at any control count; an edit box, radio button list, text or separator has no
  prominent form.
- Exact pixels, skin and font sizes are rustyfiles'; the structure (order, columns, direction,
  prominence) follows the native dialog. A DPI-unaware host app gets Windows' own dialog
  stretched from 96 DPI (blurry, as DPI virtualization does to the whole process); the picker is
  a DPI-aware process of its own and is drawn at the real scale. The answer is the same.
- The check box and the radio button list use rustyfiles' own style, not Windows' small
  squares and rings: a check box is a chip (a rounded pill with the app's label, accent border
  and a check mark when on, as in the speed test's choices in Settings), and a radio list is a
  column of rows with a dot, the selected row tinted and its dot accent-coloured (no ring).
  Their structure and placement are unchanged; only the skin is rustyfiles'.
- `FILEOPENDIALOGOPTIONS`, bit by bit:
  - acted on: `FOS_OVERWRITEPROMPT` (the replace question), `FOS_CREATEPROMPT` (the create
    question on Save), `FOS_SHAREAWARE` (a held file is put to `OnShareViolation`; without it
    the dialog shows its own file-in-use message),
    `FOS_NOVALIDATE` (the name box's own check, in Save and Open) and `FOS_NOTESTFILECREATE`
    (the Save dialog's test that a new name can be created), `FOS_STRICTFILETYPES`,
    `FOS_NOREADONLYRETURN`, `FOS_FILEMUSTEXIST` (an Open answer whose item is gone is refused)
    and `FOS_FORCEFILESYSTEM` (an Open answer outside the file-system namespace is refused;
    `phone-options.ps1` selects a real phone file),
    `FOS_PICKFOLDERS` (folder mode), `FOS_ALLOWMULTISELECT` (several files may be picked),
    `FOS_NODEREFERENCELINKS` (an Open answers the `.lnk` itself; otherwise its target),
    `FOS_FORCESHOWHIDDEN` (hidden and system files are listed), `FOS_FORCEPREVIEWPANEON` (the
    preview pane starts open) and `FOS_HIDEPINNEDPLACES` (the dialog's sidebar has no pinned
    folders);
  - inherent, also checked explicitly: `FOS_PATHMUSTEXIST` (the parent of a typed Open name and
    the folder a Save name goes in must exist; the Save create test reports it too when enabled),
    `FOS_DONTADDTORECENT` (nothing is added to recent) and `FOS_HIDEMRUPLACES` (the sidebar has
    no MRU list to hide);
  - deferred with the shell namespace: `FOS_ALLNONSTORAGEITEMS` and
    `FOS_SUPPORTSTREAMABLEITEMS` (the picker has no non-folder shell view);
  - inherent: `FOS_NOCHANGEDIR` (the picker is another process) and
    `FOS_DEFAULTNOMINIMODE` (no shell view-mode state).
- Full paths longer than 260 characters are covered by `tools/dialog-smoke/long-path.ps1`: the
  deep tree is made through `\\?\` and the normal path is passed to the dialog, as an app does
  (`LongPathsEnabled` is off). Windows' own dialog and the picker both open it and both answer
  the 8.3 short form of the path (measured with `--native`). A `\\?\` folder passed directly to
  `SHCreateItemFromParsingName` is rejected with `E_INVALIDARG` by both, so that form is not a
  usable entry. UNC paths are covered by `tools/dialog-smoke/unc.ps1` (`\\localhost\C$`: listing,
  selection and a UNC answer; SKIP when the admin share is unreachable), mapped network
  drives by `mapped-drive.ps1` (the query resolves the drive to its share and says
  `IsLocal:000b=0`), and WSL's UNC namespace by `wsl.ps1`
  (`\\wsl.localhost\<distro>\tmp\...`: Open and Save both keep the UNC path; no WSL-specific
  code; SKIP without WSL). `FOS_STRICTFILETYPES`
  and `FOS_NOREADONLYRETURN` on a `.lnk`'s resolved target are covered by
  `tools/dialog-smoke/shortcut-options.ps1`: the link is resolved before the checks, a matching
  writable target answers, and a wrong-type or read-only target shows the message and stays. A
  phone shell item's type filter is covered by `phone-options.ps1`: the listing's shown name is
  what the pattern sees.
  The native `OnShareViolation` DEFAULT UI is measured (see §2 and the share cases): Windows
  shows its own file-in-use message box.
- `EnableOpenDropDown` is Windows' split Open / Save button, measured with `--native
  --only=drop`: the button's label is the selected item (the first one at start), its left
  part performs Open / Save, and its arrow opens the app's items. Choosing an item sets
  `GetSelectedControlItem` to it and answers the dialog; the app is told `OnControlActivating`
  as the list opens, but no `OnItemSelected`. `Down` on the focused button opens the list;
  Space / Enter performs the primary action. `AddMenu` then `EnableOpenDropDown` for the same
  id fails in Windows' own dialog with `E_UNEXPECTED`, so the list is created by
  `EnableOpenDropDown(id)` + `AddControlItem` without an `AddMenu`; the probe and the picker
  use that working form. Windows also puts its own "Show previous versions" item in that list
  when exactly one file-system item is selected — a file or a folder — on an **NTFS** volume
  and the item is a normal local one (measured with `--native`: a local NTFS file and a
  directory junction have it; an online-only WPS cloud file on the same C: volume, a file on
  FAT, and a file on exFAT do not). A cloud placeholder carries the offline /
  recall-on-open / recall-on-data-access bits, and Windows leaves the command out for it even
  though the volume is NTFS; a plain reparse point without them (a junction, or a WPS cloud
  file Windows keeps on this device, which keeps its reparse tag) keeps the command. The
  picker does the same: `symlink_metadata` must succeed, those three attribute bits must be
  clear, and the volume's file system must be NTFS
  (`rf_win::fileinfo::supports_previous_versions`, asked off the UI thread when one item is
  selected, one answer kept per path). If the list is opened before that answer arrives, it
  waits at most 200 ms for it; a query that still has not answered leaves the item in. A
  deleted path, an online-only cloud placeholder, a FAT/exFAT volume, or a shell
  item without a path therefore has no such command. Choosing it moves the dialog itself
  to the shell's Previous Versions results folder — measured with `--native` and
  `--probe-folder`: the resulting folder's parsing name is
  `::{A3C3D402-E56C-4033-95F7-4885E80B0111},Attributes:0013=<attrs>&UNC=<path>&IsLocal:000b=<local>&Name=<name>&`,
  with the local drive addressed as `\\localhost\C$\…` and `IsLocal` `-1` for a drive path
  (`0` for a UNC path, measured over `\\localhost\C$`); the display name is “以前版本的
  sample.txt”. The picker builds that query (`rf_win::fileinfo::previous_versions_parsing_name`),
  takes the shell's display name and navigates the active view to `Location::Shell`; it does
  not open Properties or a separate window. The split list and dialog stay open; there is no
  `OnItemSelected` and no answer, as when Windows runs that item. The item is drawn with the
  shell's history icon and a divider above it, as Windows' list has. The results folder itself
  is drawn like Windows': only name and date modified, newest first, in day groups (今天 /
  昨天 / …), with the drive icon and without sizes. Its items are shell items whose snapshot
  time comes from the `@GMT-2026.12.04-04.12.55` shadow path (the folder answers no date
  property), read by `rf_win::shellfolder` from that path.
  `tools/dialog-smoke/previous-versions.ps1` drives the whole path from the keyboard (Down,
  Tab twice, Down, Down, Down, Enter) and asserts the probe's `OnFolderChange` parsing name and
  that the dialog stayed open without an answer. It also covers a folder, a UNC path
  (`IsLocal:000b=0`), and a `SetNavigationRoot`: Windows' own dialog reaches the system results
  folder under a root (measured with `--native --nav-root`), so the picker's root check exempts
  this location while still asking `OnFolderChanging`. Back leaves the results folder for the
  folder the command was run from, as it is an ordinary shell folder in the dialog's history;
  a refused `OnFolderChanging` keeps the command from moving and leaves the dialog open. A
  drive letter that is a mapped network drive is resolved through `WNetGetUniversalNameW`, so
  `Z:\…` uses the share's UNC path and `IsLocal:000b=0` (`tools/dialog-smoke/mapped-drive.ps1`,
  which maps the machine's own `C$` share and removes it; SKIP when loopback SMB refuses).

## 6. What a custom dialog can rely on

- The dialog API (`IFileDialogCustomize`, `IFileDialogEvents`, `IFileDialogControlEvents`,
  `IShellItemFilter`, and `IFileDialog2`'s Cancel label) is answered by the picker; controls the
  app adds, changes or hides while the dialog is open are drawn at once. A Save dialog's
  `ApplyProperties` after the answer writes the app's property store onto the picked item;
  `SetCollectedProperties` shows a field for each property whose type the property system reads
  as text, and `GetProperties` hands back what the user typed, turned into the property's own
  type, over the app's own values.
- `FOS_OVERWRITEPROMPT`, `FOS_CREATEPROMPT`, `FOS_SHAREAWARE`, `FOS_NOVALIDATE`,
  `FOS_NOTESTFILECREATE`, `FOS_STRICTFILETYPES`, `FOS_NOREADONLYRETURN`, `FOS_FILEMUSTEXIST`,
  `FOS_PATHMUSTEXIST`, `FOS_FORCEFILESYSTEM`, `FOS_PICKFOLDERS`, `FOS_ALLOWMULTISELECT`,
  `FOS_NODEREFERENCELINKS`, `FOS_FORCESHOWHIDDEN`, `FOS_FORCEPREVIEWPANEON` and
  `FOS_HIDEPINNEDPLACES` change what the picker asks, answers or shows; a non-file-system
  answer is refused under `FOS_FORCEFILESYSTEM` (see §5).
- An app that draws into the Windows dialog's window itself (a window hook, subclassing the
  dialog's HWND, DirectUI/`TaskDialog` internals) cannot be carried over: there is no Windows
  dialog window to draw into. Such an app should ask for Windows' dialog
  (`RUSTYFILES_DIALOG_OFF`, or the per-app choice in the picker's own menu).
- The keyboard is the dialog's own subset (§4): Tab order, Space / Enter, arrows, Escape and
  Alt + the letter an app's label marks. UI Automation is not there yet.
- If the picker cannot start, dies, or the user chose Windows' dialog for the app, `Show` falls
  back to Windows' own dialog (§2).

## 7. Presentation matrix (manual before a release)

100 / 125 / 150 / 200 % DPI; LTR and RTL; long labels and wrapping; dark, light and high
contrast; the smallest picker window; many controls (the band must not squeeze the name field
or the action row). A collected property's label column is 115 logical px with an 8 px gap,
the native dialog's measured column (its label static control was 173 physical px and the
edit began 12 physical px later at 150 %, i.e. 115 + 8 logical). A longer label wraps inside
that fixed column; the native dialog's own wrapping with a label wider than the column was not
measured.

The presentation was checked with screenshots of the light, dark and black themes, and of the
keyboard's ring on a push button, the check chip and the radio list. Screenshots are not stored
in this tree. A screen grab of a glass window comes out black (the glass engine's capture
exclusion), so the shots use an isolated `RUSTYFILES_CONFIG_DIR` whose `settings.toml` sets
`backdrop = "solid"`; the theme is that file's `theme`.

The machine used for the measurements was at 150 %. `control_probe` is per-monitor DPI aware
(§3), so the native reference and the picker are both drawn at that scale; §3's rectangle table
stays in 96-DPI logical units (at 150 % every number there is 1.5×; the native push button was
203 × 39, the 135 × 26 of the table times 1.5). 125 / 200 %, RTL and high contrast were not
tried and stay on this manual list.

### An old, DPI-unaware app on a scaled desktop

`control_probe --dpi-unaware` makes the probe an old app: Windows treats it as DPI-unaware and
stretches everything it draws. At the 150 % desktop this is visible and measurable:

```
control_probe --dpi-unaware --native     # Windows' own dialog: window DPI 96, 1200 × 917 physical
control_probe --dpi-unaware              # through the wrapper: the picker, window DPI 144
```

The first is soft, stretched from 96 DPI; the second is sharp, 1672 × 1061 physical in a
screenshot (not stored here). The picker is a DPI-aware process
of its own, so an old app gets the modern scaling automatically — nothing in the request or
the options turns it on, and the host's own awareness does not reach it. The dialog the app
itself would have shown is the stretched one; the answer (the paths) is the same.
