//! What the DLL asks rustyfiles and what it gets back, over a named pipe: a little-endian u32
//! length, then that many bytes of JSON.

use std::io::{Read, Write};

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Open,
    Save,
    /// Pick a folder (FOS_PICKFOLDERS).
    Folder,
}

/// One entry of the "file type" list: "Text files" and "*.txt;*.md".
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct Filter {
    pub name: String,
    pub spec: String,
}

/// The bits of `CDCONTROLSTATEF` (Windows' `IFileDialogCustomize` state words).
pub const CDCS_ENABLED: u32 = 1;
pub const CDCS_VISIBLE: u32 = 2;
pub const CDCS_ENABLEDVISIBLE: u32 = 3;

/// The bits of `FILEOPENDIALOGOPTIONS` the picker acts on (the values are Windows').
pub const FOS_OVERWRITEPROMPT: u32 = 0x0000_0002;
pub const FOS_STRICTFILETYPES: u32 = 0x0000_0004;
/// Only file-system items are returned.
pub const FOS_FORCEFILESYSTEM: u32 = 0x0000_0040;
/// The name box is returned as typed, without the dialog's own check of the name.
pub const FOS_NOVALIDATE: u32 = 0x0000_0100;
pub const FOS_PATHMUSTEXIST: u32 = 0x0000_0800;
pub const FOS_FILEMUSTEXIST: u32 = 0x0000_1000;
/// The Save dialog asks before returning a name that does not exist yet.
pub const FOS_CREATEPROMPT: u32 = 0x0000_2000;
/// A picked file that is open elsewhere is returned without the sharing question.
pub const FOS_SHAREAWARE: u32 = 0x0000_4000;
pub const FOS_NOREADONLYRETURN: u32 = 0x0000_8000;
/// The Save dialog does not test whether the named file can be created there.
pub const FOS_NOTESTFILECREATE: u32 = 0x0001_0000;
/// The pinned places are left out of the navigation pane.
pub const FOS_HIDEPINNEDPLACES: u32 = 0x0004_0000;
/// An Open dialog answers a `.lnk` shortcut with the link file itself, not its target.
pub const FOS_NODEREFERENCELINKS: u32 = 0x0010_0000;
/// Hidden and system files are shown whatever the picker's own setting says.
pub const FOS_FORCESHOWHIDDEN: u32 = 0x1000_0000;
/// The preview pane starts open.
pub const FOS_FORCEPREVIEWPANEON: u32 = 0x4000_0000;
pub const FOS_DONTADDTORECENT: u32 = 0x0200_0000;

/// What an app added to Windows' dialog with `IFileDialogCustomize`. The picker draws these in its
/// own window; the real dialog object stays the state behind them (see the DLL).
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ControlKind {
    #[default]
    PushButton,
    CheckButton,
    ComboBox,
    RadioButtonList,
    /// `AddMenu`: a button opening a menu; picking an item is an event, not a selection.
    Menu,
    /// `EnableOpenDropDown`: the split Open / Save button's item list; picking an item selects
    /// it and answers the dialog (no `OnItemSelected`).
    DropDown,
    EditBox,
    Text,
    Separator,
    /// `StartVisualGroup` / `EndVisualGroup`: the entries between them are one group.
    GroupStart,
    GroupEnd,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct ControlItem {
    pub id: u32,
    #[serde(default)]
    pub label: String,
    /// `CDCS_*` bits (`GetControlItemState` / `SetControlItemState`).
    #[serde(default = "enabled_visible")]
    pub state: u32,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct Control {
    pub id: u32,
    pub kind: ControlKind,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub items: Vec<ControlItem>,
    /// `CDCS_*` bits (`GetControlState` / `SetControlState`).
    #[serde(default = "enabled_visible")]
    pub state: u32,
    /// `AddCheckButton`'s initial state, and after the user toggles it.
    #[serde(default)]
    pub checked: bool,
    /// `AddEditBox`'s text, and after the user edits it.
    #[serde(default)]
    pub text: String,
    /// The selected item id (`GetSelectedControlItem` / `SetSelectedControlItem`), 0: none.
    #[serde(default)]
    pub selected: u32,
    #[serde(default)]
    pub prominent: bool,
}

fn enabled_visible() -> u32 {
    CDCS_ENABLEDVISIBLE
}

/// `IFileDialog::AddPlace`: a place the app puts in the dialog's navigation pane (`FDAP_TOP` or
/// `FDAP_BOTTOM`).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct Place {
    /// The name shown in the pane.
    pub name: String,
    /// The folder it opens. (The picker's places are folders it can navigate to.)
    pub path: String,
    /// `FDAP_BOTTOM`: at the bottom of the pane (false: at the top).
    #[serde(default)]
    pub bottom: bool,
}

/// What the app answers for an overwrite or a sharing violation
/// (`FDE_OVERWRITE_RESPONSE` / `FDE_SHAREVIOLATION_RESPONSE`).
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum DialogAnswer {
    #[default]
    Default,
    Accept,
    Refuse,
}

/// What the picker tells the DLL while a dialog is open. Sent as one length-prefixed JSON frame
/// after the request; the final answer is a [`Response`] frame as before, so an older DLL/app pair
/// keeps working (an old DLL never sends controls, so a new picker never sends events to it).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum PickEvent {
    ButtonClicked { id: u32 },
    CheckToggled { id: u32, checked: bool },
    ItemSelected { id: u32, item: u32 },
    ControlActivating { id: u32 },
    /// An edit box's text changed (sent on each change; the DLL mirrors it into the real dialog).
    EditText { id: u32, text: String },
    /// The name box's text changed: only keeps the DLL's `GetFileName` current, no app event.
    FileName { name: String },
    /// The selection changed; the DLL updates its live folder/name too and calls `OnSelectionChange`.
    SelectionChange { paths: Vec<String>, folder: String, file_name: String },
    /// The user moved to another folder; the DLL calls `OnFolderChange`.
    FolderChange { folder: String },
    /// The chosen file type changed; the DLL calls `OnTypeChange`.
    TypeChange { index: u32 },
    /// The user is about to go to another folder: the DLL asks the app's `OnFolderChanging`
    /// and answers with [`PickUpdate::FolderChangingAnswer`]. The view waits for it.
    FolderChanging { folder: String },
    /// The user chose a file that already exists in a Save dialog: the DLL asks
    /// `OnOverwrite` and answers with [`PickUpdate::OverwriteAnswer`].
    OverwriteCheck { path: String },
    /// The Save dialog is about to ask its create question (`FOS_CREATEPROMPT`) for a name that
    /// does not exist: the DLL asks the app's `OnFileOk` first, as Windows' dialog does, and
    /// answers with [`PickUpdate::FileOkAnswer`].
    FileOkCheck { path: String },
    /// The chosen file has a sharing violation: the DLL asks `OnShareViolation` and answers
    /// with [`PickUpdate::ShareViolationAnswer`].
    ShareViolationCheck { path: String },
    /// Which of a folder's items the app's `IShellItemFilter` hides (`SetFilter`); answered
    /// with [`PickUpdate::FilterAnswer`].
    FilterCheck { folder: String, paths: Vec<String> },
    /// The picker's own window, once it exists, for `IOleWindow::GetWindow`. Sent only when the
    /// request set `window_events`, so an old DLL never receives a variant it cannot decode.
    Window { hwnd: isize },
}

/// What the DLL tells the picker while the app calls `IFileDialogCustomize`'s setters. One
/// length-prefixed JSON frame after the request (the pipe is duplex).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "update", rename_all = "snake_case")]
pub enum PickUpdate {
    ControlState { id: u32, state: u32 },
    ControlLabel { id: u32, label: String },
    ItemState { id: u32, item: u32, state: u32 },
    ItemText { id: u32, item: u32, label: String },
    Items { id: u32, items: Vec<ControlItem> },
    Selected { id: u32, item: u32 },
    Checked { id: u32, checked: bool },
    Text { id: u32, text: String },
    /// A control the app added while the dialog is open (`IFileDialogCustomize::Add*`).
    AddControl { control: Control },
    /// `MakeProminent` while the dialog is open.
    Prominent { id: u32 },
    /// `SetTitle` while the dialog is open.
    Title { title: String },
    /// `SetOkButtonLabel` while the dialog is open.
    OkLabel { label: String },
    /// `SetFileName` while the dialog is open: the name box follows.
    FileName { name: String },
    /// `SetFileTypes` while the dialog is open: the file type list follows, with the selected
    /// index (clamped to the list).
    FileTypes { filters: Vec<Filter>, index: u32 },
    /// `SetFileTypeIndex` while the dialog is open.
    FileTypeIndex { index: u32 },
    /// `SetDefaultExtension` while the dialog is open.
    DefaultExtension { ext: String },
    /// `SetCancelButtonLabel` while the dialog is open.
    CancelLabel { label: String },
    /// `SetFileNameLabel` while the dialog is open.
    FileNameLabel { label: String },
    /// `SetOptions` while the dialog is open (the `FOS_*` bits).
    Options { options: u32 },
    /// `Close`: the picker closes as if the user had cancelled. The DLL returns the HRESULT
    /// the app gave `Close` from `Show`.
    Close,
    /// The app's answer to [`PickEvent::FolderChanging`]; `allow` false is `S_FALSE`.
    FolderChangingAnswer { folder: String, allow: bool },
    /// The app's answer to [`PickEvent::OverwriteCheck`].
    OverwriteAnswer { path: String, answer: DialogAnswer },
    /// The app's answer to [`PickEvent::FileOkCheck`]: `allow` false is `S_FALSE`, and the dialog
    /// stays open for another try.
    FileOkAnswer { path: String, allow: bool },
    /// The app's answer to [`PickEvent::ShareViolationCheck`].
    ShareViolationAnswer { path: String, answer: DialogAnswer },
    /// The paths [`PickEvent::FilterCheck`] asked about that the app's filter hides.
    FilterAnswer { folder: String, hidden: Vec<String> },
    /// `AddPlace` while the dialog is open: the pane's app places as they now stand.
    Places { places: Vec<Place> },
    /// `SetNavigationRoot` while the dialog is open (empty: no limit).
    NavigationRoot { root: String },
    /// `SetFilter` while the dialog is open: the listing on screen is filtered from now on.
    FilterSet,
}

/// One property a Save dialog collects from the user (`SetCollectedProperties`): the canonical
/// name (the property store's key), the label the property system gives it, the field's hint,
/// and the value the app set (so the field starts filled).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct CollectedProperty {
    pub canonical: String,
    pub label: String,
    #[serde(default)]
    pub invitation: String,
    #[serde(default)]
    pub value: String,
    /// The property's `VARTYPE` (`VARENUM`: `VT_LPWSTR`, `VT_UI4`, `VT_FILETIME`, ...). The value
    /// above is its text for the field; the DLL turns what the user typed into this type. 0 is a
    /// string (an older DLL sent no type and only string-valued properties).
    #[serde(default)]
    pub vt: u32,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct Request {
    pub mode: Mode,
    /// Several files may be picked (open only).
    pub multi: bool,
    pub title: String,
    pub ok_label: String,
    /// `SetCancelButtonLabel`: the Cancel button's words (empty: the picker's own).
    #[serde(default)]
    pub cancel_label: String,
    /// `SetFileNameLabel`: the name field's label (empty: the picker's own).
    #[serde(default)]
    pub file_name_label: String,
    /// The `FOS_*` bits of `SetOptions` (see the constants above); the picker enforces the ones
    /// it can act on.
    #[serde(default)]
    pub options: u32,
    /// Folder to start in (the app's choice, else its default).
    pub folder: Option<String>,
    pub file_name: String,
    pub filters: Vec<Filter>,
    /// 1-based, like the COM API.
    pub filter_index: u32,
    /// Without the dot ("txt"); added on save when the name has no extension.
    pub default_ext: String,
    pub overwrite_prompt: bool,
    /// The calling app's window (the picker stays above it).
    pub owner: isize,
    /// The calling app's exe name, for the window title.
    pub app: String,
    /// Open only: the app takes a FOLDER as the answer too, and this is what its OK button says while a folder is the choice
    /// ("Select Folder"). Empty: files only, as an Open dialog is. See [`folder_label_from`]. (A DLL older than this field does not
    /// send it.)
    #[serde(default)]
    pub folder_label: String,
    /// Whether `folder` is the app's own choice (it called SetFolder, or named a file with its path), or only a default (its
    /// SetDefaultFolder, Windows' memory of the last folder, nothing). `None` from a DLL older than this field. A default gives way
    /// to the folder last picked in for this app, as Windows' own dialog does with its memory (HANO on Discord, 2026-12-05).
    #[serde(default)]
    pub folder_from_app: Option<bool>,
    /// The controls the app added with `IFileDialogCustomize`, in the order it added them. (An old
    /// picker ignores the field; an old DLL never sends it.)
    #[serde(default)]
    pub controls: Vec<Control>,
    /// Whether this DLL understands the interactive events (`FolderChanging`,
    /// `OverwriteCheck`, `ShareViolationCheck`). An older DLL does not; the picker must not wait
    /// for an answer it will never get.
    #[serde(default)]
    pub live_events: bool,
    /// Whether this DLL understands [`PickEvent::FileOkCheck`]: the picker asks `OnFileOk`
    /// before the Save dialog's create question, as Windows' dialog does. (An older DLL never
    /// sent it; the picker then asks the create question first.)
    #[serde(default)]
    pub file_ok_events: bool,
    /// The app set an `IShellItemFilter` (`SetFilter`): the picker asks which items to hide.
    #[serde(default)]
    pub has_filter: bool,
    /// `AddPlace` entries, in the order the app added them. (An old DLL never sends it.)
    #[serde(default)]
    pub places: Vec<Place>,
    /// `SetNavigationRoot`: navigation stays in this folder and below it. Empty: no limit. (A
    /// path the picker cannot use, such as a non-filesystem shell item, is empty.)
    #[serde(default)]
    pub navigation_root: String,
    /// `SetClientGuid`: the state this dialog keeps (the picker remembers its folder per app;
    /// with a GUID it is remembered per GUID instead).
    #[serde(default)]
    pub client_guid: String,
    /// `ClearClientData`: do not start in the folder remembered for this dialog.
    #[serde(default)]
    pub clear_client_data: bool,
    /// Whether this DLL understands [`PickEvent::Window`] and wants the picker's HWND for
    /// `IOleWindow::GetWindow`. (An old picker ignores it; an old DLL never sends it.)
    #[serde(default)]
    pub window_events: bool,
    /// The properties the app asked the dialog to collect (`SetCollectedProperties`): a field
    /// is shown for each, and what the user types comes back in the response. (An old picker
    /// ignores the field; an old DLL never sends it.)
    #[serde(default)]
    pub collected: Vec<CollectedProperty>,
}

/// Whether an app that showed an Open dialog also takes a folder from it, from what its OK button says for each kind of selection.
///
/// Windows' Open dialog never answers with a folder: OK on a folder goes into it. Some programs make it answer with one anyway, by
/// hooking the dialog's window: the JetBrains runtime does (IntelliJ IDEA's "Open File or Project": a project is a folder), and it
/// renames the OK button to "Select Folder" while a folder is selected and back to "Open" for a file. The hook cannot work on our
/// window, but the renaming goes through the dialog object, which is ours: an app that gives the button ANOTHER label for a folder
/// than for a file means that OK chooses that folder. The result is the folder's label, or nothing when the app makes no difference
/// (it names the button once, or not at all). Pure.
pub fn folder_label_from(for_folder: &str, for_file: &str) -> String {
    let (folder, file) = (for_folder.trim(), for_file.trim());
    if folder.is_empty() || folder == file { String::new() } else { folder.to_string() }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct Response {
    pub ok: bool,
    pub paths: Vec<String>,
    pub filter_index: u32,
    /// The user chose Windows' own dialog for this app ("Use Windows' dialog for this app", issue 371): the DLL shows it now, set
    /// up as the app asked. (A rustyfiles older than this field does not send it.)
    #[serde(default)]
    pub windows: bool,
    /// The picker asked the app's `OnFileOk` before its create question and the app accepted:
    /// the DLL does not ask again now that the answer is here. (A picker older than this field
    /// does not send it; the DLL then asks `OnFileOk` as before.)
    #[serde(default)]
    pub file_ok: bool,
    /// What the user typed into the collected property fields (`SetCollectedProperties`): the
    /// canonical name and the value. (An old DLL ignores the field.)
    #[serde(default)]
    pub collected: Vec<CollectedProperty>,
}

/// The programs whose Open / Save windows stay Windows' own (issue 371: "a per-app blacklist ... One incompatible app wouldn't
/// force the feature off for everyone"): one program name per line ("myapp.exe"), in `%LOCALAPPDATA%\rustyfiles`. rustyfiles
/// writes it from its settings (`Settings::dialog_windows_apps`); the DLL, loaded in the app that asks, only reads it. A test
/// copy (`RUSTYFILES_CONFIG_DIR`) keeps its own.
pub fn windows_apps_path() -> Option<std::path::PathBuf> {
    if let Some(dir) = std::env::var_os("RUSTYFILES_CONFIG_DIR") {
        return Some(std::path::PathBuf::from(dir).join(WINDOWS_APPS_FILE));
    }
    std::env::var_os("LOCALAPPDATA").map(|base| std::path::PathBuf::from(base).join("rustyfiles").join(WINDOWS_APPS_FILE))
}

pub const WINDOWS_APPS_FILE: &str = "dialog-windows-apps.txt";

/// Programs that get the rustyfiles picker even when they add custom controls to Windows'
/// dialog. One program name per line, in `%LOCALAPPDATA%\rustyfiles`, read by the DLL. The
/// custom controls are not shown; only use this for apps whose save/open flow does not need them.
pub const RUSTYFILES_APPS_FILE: &str = "dialog-rustyfiles-apps.txt";

pub fn rustyfiles_apps_path() -> Option<std::path::PathBuf> {
    if let Some(dir) = std::env::var_os("RUSTYFILES_CONFIG_DIR") {
        return Some(std::path::PathBuf::from(dir).join(RUSTYFILES_APPS_FILE));
    }
    std::env::var_os("LOCALAPPDATA").map(|base| std::path::PathBuf::from(base).join("rustyfiles").join(RUSTYFILES_APPS_FILE))
}

/// The force list uses the same one-name-per-line grammar as the Windows list.
pub fn rustyfiles_app_listed(text: &str, exe: &str) -> bool {
    windows_app_listed(text, exe)
}

/// Whether the list file's text names `exe` (any case; blank lines and lines starting with '#' are not names). Pure.
pub fn windows_app_listed(text: &str, exe: &str) -> bool {
    let exe = exe.trim();
    !exe.is_empty() && text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).any(|l| l.eq_ignore_ascii_case(exe))
}

/// The list file's text for these programs.
pub fn windows_apps_text(apps: &[String]) -> String {
    let mut out = String::from("# Programs whose Open / Save windows stay Windows' own. Written by rustyfiles from Settings > Advanced.\n");
    for a in apps {
        out.push_str(a.trim());
        out.push('\n');
    }
    out
}

pub fn write_msg<T: Serialize>(w: &mut impl Write, msg: &T) -> std::io::Result<()> {
    let body = serde_json::to_vec(msg)?;
    w.write_all(&(body.len() as u32).to_le_bytes())?;
    w.write_all(&body)?;
    w.flush()
}

pub fn read_msg<T: for<'a> Deserialize<'a>>(r: &mut impl Read) -> std::io::Result<T> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > 16 << 20 {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "message too large"));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    serde_json::from_slice(&body).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

/// Does `name` match one of the patterns of `spec` ("*.txt;*.md", "*.*", "*")?
pub fn matches(spec: &str, name: &str) -> bool {
    let name = name.to_lowercase();
    spec.split(';').map(|p| p.trim().to_lowercase()).filter(|p| !p.is_empty()).any(|p| glob(&p, &name))
}

fn glob(p: &str, s: &str) -> bool {
    if p == "*" || p == "*.*" {
        return true;
    }
    // '*' any run, '?' one char
    let (p, s): (Vec<char>, Vec<char>) = (p.chars().collect(), s.chars().collect());
    let (mut pi, mut si, mut star, mut mark) = (0, 0, None, 0);
    while si < s.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = si;
            pi += 1;
        } else if let Some(st) = star {
            pi = st + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// The first concrete extension of a spec ("*.txt;*.md" -> "txt"), for adding to saved names.
pub fn first_ext(spec: &str) -> Option<String> {
    spec.split(';').map(str::trim).find_map(|p| p.strip_prefix("*.").filter(|e| !e.is_empty() && !e.contains(['*', '?'])).map(str::to_string))
}

#[cfg(test)]
mod tests {
    /// Issue 371: the per-app list, as the DLL reads it.
    #[test]
    fn the_windows_dialog_list_names_programs_in_any_case() {
        let text = super::windows_apps_text(&["MyApp.exe".into(), "other.exe".into()]);
        assert!(super::windows_app_listed(&text, "myapp.exe"));
        assert!(super::windows_app_listed(&text, "OTHER.EXE"));
        assert!(!super::windows_app_listed(&text, "notepad.exe"));
        assert!(!super::windows_app_listed(&text, ""), "an app that did not say its name is never listed");
        assert!(!super::windows_app_listed("# myapp.exe\n", "myapp.exe"), "a comment is not a name");
    }

    use super::*;

    #[test]
    fn an_app_takes_folders_when_its_button_says_something_else_for_a_folder() {
        // the JetBrains runtime: "Select Folder" while a folder is selected, "Open" for a file
        assert_eq!(folder_label_from("Select Folder", "Open"), "Select Folder");
        assert_eq!(folder_label_from(" Klasör Seç ", "Aç"), "Klasör Seç");
        // only the folder gets a label
        assert_eq!(folder_label_from("Choose", ""), "Choose");
        // no difference, or no label at all: an ordinary Open dialog
        assert_eq!(folder_label_from("Open", "Open"), "");
        assert_eq!(folder_label_from("", ""), "");
        assert_eq!(folder_label_from("", "Open"), "");
        assert_eq!(folder_label_from("Import", " Import "), "");
    }

    #[test]
    fn a_request_from_an_older_dll_has_no_folder_label() {
        let mut v = serde_json::to_value(Request::default()).unwrap();
        v.as_object_mut().unwrap().remove("folder_label");
        let r: Request = serde_json::from_value(v).unwrap();
        assert_eq!(r.folder_label, "");
    }

    /// The DLL lives inside other programs, where a panic ends the program: whatever comes down the pipe (cut short, a wild length,
    /// bytes that are not JSON, JSON of the wrong shape) is an error, never a panic.
    #[test]
    fn garbage_on_the_pipe_is_an_error_not_a_panic() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..2000 {
            let n = (next() % 64) as usize;
            let mut bytes: Vec<u8> = (0..n).map(|_| next() as u8).collect();
            if round % 3 == 0 && bytes.len() >= 4 {
                // a believable length in front of the garbage
                let len = (bytes.len() - 4) as u32;
                bytes[..4].copy_from_slice(&len.to_le_bytes());
            }
            let _ = super::read_msg::<Request>(&mut bytes.as_slice());
            let _ = super::read_msg::<Response>(&mut bytes.as_slice());
        }
        let mut wrong_shape = Vec::new();
        super::write_msg(&mut wrong_shape, &serde_json::json!({ "mode": 7, "paths": "x" })).unwrap();
        assert!(super::read_msg::<Response>(&mut wrong_shape.as_slice()).is_err());
        let huge = (u32::MAX).to_le_bytes();
        assert!(super::read_msg::<Request>(&mut huge.as_slice()).is_err());
    }

    #[test]
    fn round_trip() {
        let r = Request { mode: Mode::Save, title: "Kaydet".into(), filters: vec![Filter { name: "Metin".into(), spec: "*.txt".into() }], filter_index: 1, ..Default::default() };
        let mut buf = Vec::new();
        write_msg(&mut buf, &r).unwrap();
        assert_eq!(read_msg::<Request>(&mut buf.as_slice()).unwrap(), r);
    }

    fn control(kind: ControlKind, id: u32) -> Control {
        Control { id, kind, label: format!("label {id}"), state: CDCS_ENABLEDVISIBLE, ..Default::default() }
    }

    #[test]
    fn every_control_kind_round_trips_in_order() {
        let r = Request {
            controls: vec![
                control(ControlKind::Text, 1),
                control(ControlKind::GroupStart, 2),
                control(ControlKind::PushButton, 10),
                control(ControlKind::CheckButton, 11),
                control(ControlKind::ComboBox, 12),
                control(ControlKind::RadioButtonList, 13),
                control(ControlKind::EditBox, 14),
                control(ControlKind::Menu, 15),
                control(ControlKind::DropDown, 16),
                control(ControlKind::Separator, 17),
                control(ControlKind::GroupEnd, 18),
            ],
            ..Default::default()
        };
        let mut buf = Vec::new();
        write_msg(&mut buf, &r).unwrap();
        let back: Request = read_msg(&mut buf.as_slice()).unwrap();
        assert_eq!(back, r, "the controls and their order survive the pipe");
        assert_eq!(back.controls[3].state, CDCS_ENABLEDVISIBLE);
    }

    #[test]
    fn a_control_without_a_state_word_is_enabled_and_visible() {
        // (an older DLL may send none; the serde default is what the picker reads)
        let json = r#"{"id":1,"kind":"push_button","label":"b"}"#;
        let c: Control = serde_json::from_str(json).unwrap();
        assert_eq!(c.state, CDCS_ENABLEDVISIBLE);
        assert!(!c.checked && !c.prominent && c.selected == 0);
    }

    #[test]
    fn an_old_request_has_no_controls() {
        let mut v = serde_json::to_value(Request::default()).unwrap();
        v.as_object_mut().unwrap().remove("controls");
        let r: Request = serde_json::from_value(v).unwrap();
        assert!(r.controls.is_empty());
    }

    #[test]
    fn collected_properties_round_trip_and_an_old_peer_has_none() {
        let prop = CollectedProperty {
            canonical: "System.Title".into(),
            label: "Title".into(),
            invitation: "Add a title".into(),
            value: "From the app".into(),
            vt: 31, // VT_LPWSTR
        };
        let r = Request { collected: vec![prop.clone()], ..Default::default() };
        let mut buf = Vec::new();
        write_msg(&mut buf, &r).unwrap();
        let back: Request = read_msg(&mut buf.as_slice()).unwrap();
        assert_eq!(back.collected, r.collected, "the fields survive the pipe");

        // (a DLL older than the field sends none: the picker shows no property fields)
        let mut v = serde_json::to_value(Request::default()).unwrap();
        v.as_object_mut().unwrap().remove("collected");
        let old: Request = serde_json::from_value(v).unwrap();
        assert!(old.collected.is_empty());

        let resp = Response { ok: true, paths: vec![], filter_index: 1, windows: false, collected: r.collected.clone(), ..Default::default() };
        let mut buf = Vec::new();
        write_msg(&mut buf, &resp).unwrap();
        let back: Response = read_msg(&mut buf.as_slice()).unwrap();
        assert_eq!(back.collected, r.collected, "the answers survive the pipe");
    }

    #[test]
    fn an_old_request_has_the_pickers_own_labels_and_options() {
        let mut v = serde_json::to_value(Request::default()).unwrap();
        let obj = v.as_object_mut().unwrap();
        obj.remove("cancel_label");
        obj.remove("file_name_label");
        obj.remove("options");
        let r: Request = serde_json::from_value(v).unwrap();
        assert!(r.cancel_label.is_empty() && r.file_name_label.is_empty());
        assert_eq!(r.options, 0);
    }

    #[test]
    fn the_apps_labels_and_options_reach_the_picker() {
        let r = Request {
            cancel_label: "Dismiss".into(),
            file_name_label: "Path".into(),
            options: FOS_FILEMUSTEXIST | FOS_STRICTFILETYPES,
            ..Default::default()
        };
        let mut buf = Vec::new();
        write_msg(&mut buf, &r).unwrap();
        let back: Request = read_msg(&mut buf.as_slice()).unwrap();
        assert_eq!((back.cancel_label.as_str(), back.file_name_label.as_str()), ("Dismiss", "Path"));
        assert!(back.options & FOS_FILEMUSTEXIST != 0 && back.options & FOS_STRICTFILETYPES != 0);
    }

    /// The fields added later are additive: an old DLL's request decodes with
    /// them at their defaults, and an old picker ignores them when they are there.
    #[test]
    fn old_and_new_pairs_speak_the_same_wire_format() {
        let mut v = serde_json::to_value(Request::default()).unwrap();
        let obj = v.as_object_mut().unwrap();
        for key in [
            "cancel_label",
            "file_name_label",
            "options",
            "controls",
            "live_events",
            "file_ok_events",
            "has_filter",
            "places",
            "navigation_root",
            "client_guid",
            "clear_client_data",
            "folder_label",
            "window_events",
        ] {
            obj.remove(key);
        }
        let old: Request = serde_json::from_value(v).unwrap();
        assert!(!old.live_events && !old.file_ok_events && !old.has_filter, "an old DLL gets no interactive questions");
        assert!(old.controls.is_empty() && old.places.is_empty() && old.navigation_root.is_empty());
        assert_eq!((old.options, old.cancel_label.as_str()), (0, ""));
        assert!(old.client_guid.is_empty() && !old.clear_client_data && !old.window_events);

        // (an older picker's request struct: the fields it had then)
        #[derive(serde::Deserialize)]
        struct OldRequest {
            mode: Mode,
            multi: bool,
            title: String,
            ok_label: String,
            folder: Option<String>,
            file_name: String,
            filters: Vec<Filter>,
            filter_index: u32,
            default_ext: String,
            overwrite_prompt: bool,
            owner: isize,
            app: String,
        }
        let new = Request {
            title: "Save".into(),
            cancel_label: "Dismiss".into(),
            places: vec![Place { name: "P".into(), path: r"C:\P".into(), bottom: true }],
            navigation_root: r"C:\P".into(),
            ..Default::default()
        };
        let old: OldRequest = serde_json::from_str(&serde_json::to_string(&new).unwrap()).unwrap();
        assert_eq!(old.title, "Save");
    }

    #[test]
    fn the_apps_places_and_navigation_root_reach_the_picker() {
        let r = Request {
            places: vec![
                Place { name: "Project".into(), path: r"C:\Project".into(), bottom: false },
                Place { name: "Scratch".into(), path: r"D:\Scratch".into(), bottom: true },
            ],
            navigation_root: r"C:\Project".into(),
            client_guid: "a1b2c3d4-0000-0000-0000-000000000000".into(),
            clear_client_data: true,
            ..Default::default()
        };
        let mut buf = Vec::new();
        write_msg(&mut buf, &r).unwrap();
        let back: Request = read_msg(&mut buf.as_slice()).unwrap();
        assert_eq!(back.places, r.places, "the places and their side survive the pipe");
        assert_eq!(back.navigation_root, r.navigation_root);
        assert_eq!(back.client_guid, r.client_guid);
        assert!(back.clear_client_data);

        // an older DLL sends neither: no places, no limit
        let mut v = serde_json::to_value(Request::default()).unwrap();
        let obj = v.as_object_mut().unwrap();
        obj.remove("places");
        obj.remove("navigation_root");
        let old: Request = serde_json::from_value(v).unwrap();
        assert!(old.places.is_empty() && old.navigation_root.is_empty());
    }

    #[test]
    fn events_and_updates_round_trip() {
        let events = [
            PickEvent::ButtonClicked { id: 10 },
            PickEvent::CheckToggled { id: 11, checked: true },
            PickEvent::ItemSelected { id: 12, item: 2 },
            PickEvent::ControlActivating { id: 14 },
            PickEvent::EditText { id: 14, text: "typed".into() },
            PickEvent::FileName { name: "a.txt".into() },
            PickEvent::SelectionChange { paths: vec![r"C:\a.txt".into()], folder: r"C:\".into(), file_name: "a.txt".into() },
            PickEvent::FolderChange { folder: r"C:\Windows".into() },
            PickEvent::TypeChange { index: 2 },
            PickEvent::FolderChanging { folder: r"C:\Windows".into() },
            PickEvent::OverwriteCheck { path: r"C:\a.txt".into() },
            PickEvent::FileOkCheck { path: r"C:\a.txt".into() },
            PickEvent::ShareViolationCheck { path: r"C:\a.txt".into() },
            PickEvent::FilterCheck { folder: r"C:\Windows".into(), paths: vec![r"C:\Windows\a.txt".into()] },
            PickEvent::Window { hwnd: 0x1234 },
        ];
        for e in events {
            let json = serde_json::to_value(&e).unwrap();
            assert!(json.get("event").is_some(), "an event frame is tagged: {json}");
            let back: PickEvent = serde_json::from_value(json).unwrap();
            assert_eq!(back, e);
        }
        let updates = [
            PickUpdate::ControlState { id: 12, state: 0 },
            PickUpdate::ControlLabel { id: 11, label: "x".into() },
            PickUpdate::ItemState { id: 12, item: 1, state: 0 },
            PickUpdate::ItemText { id: 12, item: 1, label: "y".into() },
            PickUpdate::Items { id: 12, items: vec![ControlItem { id: 1, label: "a".into(), state: CDCS_ENABLEDVISIBLE }] },
            PickUpdate::Selected { id: 12, item: 1 },
            PickUpdate::Checked { id: 11, checked: true },
            PickUpdate::Text { id: 14, text: "z".into() },
            PickUpdate::AddControl { control: control(ControlKind::PushButton, 20) },
            PickUpdate::Prominent { id: 20 },
            PickUpdate::Title { title: "Title".into() },
            PickUpdate::OkLabel { label: "Go".into() },
            PickUpdate::FileName { name: "set.txt".into() },
            PickUpdate::FileTypes {
                filters: vec![Filter { name: "Text".into(), spec: "*.txt".into() }],
                index: 1,
            },
            PickUpdate::FileTypeIndex { index: 1 },
            PickUpdate::DefaultExtension { ext: "txt".into() },
            PickUpdate::CancelLabel { label: "Dismiss".into() },
            PickUpdate::FileNameLabel { label: "Path".into() },
            PickUpdate::Options { options: FOS_FILEMUSTEXIST },
            PickUpdate::Close,
            PickUpdate::FolderChangingAnswer { folder: r"C:\Windows".into(), allow: false },
            PickUpdate::OverwriteAnswer { path: r"C:\a.txt".into(), answer: DialogAnswer::Refuse },
            PickUpdate::FileOkAnswer { path: r"C:\a.txt".into(), allow: false },
            PickUpdate::ShareViolationAnswer { path: r"C:\a.txt".into(), answer: DialogAnswer::Accept },
            PickUpdate::FilterAnswer { folder: r"C:\Windows".into(), hidden: vec![r"C:\Windows\a.txt".into()] },
            PickUpdate::Places { places: vec![Place { name: "Project".into(), path: r"C:\Project".into(), bottom: true }] },
            PickUpdate::NavigationRoot { root: r"C:\Project".into() },
            PickUpdate::FilterSet,
        ];
        for u in updates {
            let json = serde_json::to_value(&u).unwrap();
            assert!(json.get("update").is_some(), "an update frame is tagged: {json}");
            let back: PickUpdate = serde_json::from_value(json).unwrap();
            assert_eq!(back, u);
        }
    }

    #[test]
    fn patterns() {
        assert!(matches("*.txt;*.md", "Notlar.MD"));
        assert!(!matches("*.txt;*.md", "a.rs"));
        assert!(matches("*.*", "README"));
        assert!(matches("rapor-??.pdf", "rapor-01.pdf"));
        assert!(!matches("rapor-??.pdf", "rapor-1.pdf"));
        assert_eq!(first_ext("*.jpg;*.jpeg"), Some("jpg".into()));
        assert_eq!(first_ext("*.*"), None);
    }
}
