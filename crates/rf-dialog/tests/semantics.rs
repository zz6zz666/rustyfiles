//! End-to-end semantics of the dialog wrapper, without rustyfiles' UI: the in-process DLL
//! serves FileOpenDialog and this same binary, re-run with `--pick`, plays the stand-in picker.
//! Every event, live getter and update the app can observe is asserted.
//!
//! `cargo test -p rf-dialog --test semantics`

use std::cell::RefCell;
use std::ffi::c_void;
use std::rc::Rc;

use windows::Win32::Foundation::ERROR_CANCELLED;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, IClassFactory};
use windows::Win32::System::Ole::IOleWindow;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    CDCONTROLSTATEF, FDAP_TOP, FDE_OVERWRITE_RESPONSE, FDE_SHAREVIOLATION_RESPONSE, FDEOR_ACCEPT, FDEOR_REFUSE, FDESVR_ACCEPT,
    FDESVR_REFUSE, FOS_FILEMUSTEXIST, FOS_FORCESHOWHIDDEN, FOS_STRICTFILETYPES, FileOpenDialog, FileSaveDialog, IFileDialog,
    IFileDialog2, IFileDialogControlEvents, IFileDialogControlEvents_Impl, IFileDialogCustomize, IFileDialogEvents,
    IFileDialogEvents_Impl, IFileOpenDialog, IFileSaveDialog, IShellItem, IShellItemFilter, IShellItemFilter_Impl,
    SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::Shell::PropertiesSystem::{
    IPropertyDescriptionList, IPropertyStore, PSCreateMemoryPropertyStore, PSGetPropertyDescriptionListFromString,
};
use windows::core::{GUID, IUnknown, Interface, PCWSTR, PWSTR, Ref, Result, w};
use windows_core::{BOOL as WBOOL, implement};

use rustyfiles_dialog::proto::{CDCS_ENABLED, CDCS_VISIBLE, ControlKind, DialogAnswer, PickUpdate, Request};

#[path = "support/mock_picker.rs"]
mod mock_picker;

fn text(p: PWSTR) -> String {
    unsafe { p.to_string() }.unwrap_or_default()
}

/// The app's item filter (`SetFilter`): hides win.ini.
#[implement(IShellItemFilter)]
struct AppFilter;

impl IShellItemFilter_Impl for AppFilter_Impl {
    fn IncludeItem(&self, psi: Ref<IShellItem>) -> Result<()> {
        let name = psi.ok().ok().and_then(|i| unsafe { i.GetDisplayName(SIGDN_FILESYSPATH) }.ok()).map(text).unwrap_or_default();
        if name.ends_with("win.ini") {
            // S_FALSE: hide this item
            Err(windows::core::Error::from_hresult(windows::Win32::Foundation::S_FALSE))
        } else {
            Ok(())
        }
    }
    fn GetEnumFlagsForItem(&self, _: Ref<IShellItem>) -> Result<u32> {
        Ok(0)
    }
}

#[implement(IFileDialogEvents, IFileDialogControlEvents)]
struct Sink {
    log: Rc<RefCell<Vec<String>>>,
    /// The dialog the app holds, for the setters that live on `IFileDialog`/`IFileDialog2`.
    dialog: IFileDialog,
    /// Say no to the folder the dialog is about to open (the opening `OnFolderChanging`).
    deny_start: bool,
    /// The setters in `OnFolderChange` run once, on the opening event.
    changed: std::sync::atomic::AtomicBool,
    /// Call `Close(ERROR_CANCELLED)` from the opening `OnFolderChange`.
    close_start: bool,
}

impl Sink_Impl {
    fn push(&self, line: String) {
        self.log.borrow_mut().push(line);
    }
}

impl IFileDialogEvents_Impl for Sink_Impl {
    fn OnFileOk(&self, dialog: Ref<IFileDialog>) -> Result<()> {
        let mut line = "OnFileOk".to_string();
        if let Ok(dialog) = dialog.ok()
            && let Ok(item) = unsafe { dialog.GetResult() }
            && let Ok(p) = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }
        {
            line += &format!(" result={}", text(p));
        }
        self.push(line);
        Ok(())
    }
    fn OnFolderChanging(&self, _: Ref<IFileDialog>, folder: Ref<IShellItem>) -> Result<()> {
        let mut line = "OnFolderChanging".to_string();
        let mut deny = false;
        if let Ok(folder) = folder.ok()
            && let Ok(p) = unsafe { folder.GetDisplayName(SIGDN_FILESYSPATH) }
        {
            let path = text(p);
            deny = path.ends_with("System32");
            line += &format!(" folder={path}");
        }
        self.push(line);
        if deny || self.deny_start {
            Err(windows::core::Error::from_hresult(windows::Win32::Foundation::S_FALSE))
        } else {
            Ok(())
        }
    }
    fn OnFolderChange(&self, dialog: Ref<IFileDialog>) -> Result<()> {
        let mut line = "OnFolderChange".to_string();
        if let Ok(dialog) = dialog.ok() {
            if let Ok(folder) = unsafe { dialog.GetFolder() }
                && let Ok(p) = unsafe { folder.GetDisplayName(SIGDN_FILESYSPATH) }
            {
                line += &format!(" folder={}", text(p));
            }
            if self.close_start {
                let _ = unsafe { dialog.Close(ERROR_CANCELLED.to_hresult()) };
                self.push(line);
                return Ok(());
            }
            // Setters from the first folder change, before the picker's update pipe exists: the
            // dialog must build the request from what they left, and send the controls as they
            // stand once it connects.
            let first = !self.changed.swap(true, std::sync::atomic::Ordering::Relaxed);
            if first {
                if let Ok(custom) = dialog.cast::<IFileDialogCustomize>() {
                    let _ = unsafe { custom.SetControlState(10, CDCONTROLSTATEF(CDCS_VISIBLE as i32)) };
                    // (a control that did not exist when the dialog was set up)
                    let _ = unsafe { custom.AddPushButton(40, w!("added in folder change")) };
                }
                // The other dialog-wide setters an opening handler may call.
                unsafe {
                    let _ = dialog.SetFileName(w!("from folder change.txt"));
                    let _ = dialog.SetFileTypeIndex(2);
                    let _ = dialog.SetDefaultExtension(w!("nb"));
                    let opening_options = dialog.SetOptions(FOS_FILEMUSTEXIST | FOS_STRICTFILETYPES | FOS_FORCESHOWHIDDEN);
                    line += &format!(" set_options={opening_options:?}");
                    let _ = dialog.SetFileNameLabel(w!("Path from event"));
                    if let Ok(d2) = dialog.cast::<IFileDialog2>() {
                        let _ = d2.SetCancelButtonLabel(w!("Dismiss from event"));
                    }
                    let item: Result<IShellItem> = SHCreateItemFromParsingName(w!("C:\\Windows"), None);
                    if let Ok(item) = item {
                        let _ = dialog.AddPlace(&item, FDAP_TOP);
                        if let Ok(d2) = dialog.cast::<IFileDialog2>() {
                            let _ = d2.SetNavigationRoot(&item);
                        }
                    }
                    let filter: IShellItemFilter = AppFilter.into();
                    let _ = dialog.SetFilter(&filter);
                }
            }
        }
        self.push(line);
        Ok(())
    }
    fn OnSelectionChange(&self, dialog: Ref<IFileDialog>) -> Result<()> {
        let mut line = "OnSelectionChange".to_string();
        if let Ok(dialog) = dialog.ok() {
            if let Ok(name) = unsafe { dialog.GetFileName() } {
                line += &format!(" name={}", text(name));
            }
            if let Ok(open) = dialog.cast::<IFileOpenDialog>() {
                if let Ok(items) = unsafe { open.GetResults() }
                    && let Ok(n) = unsafe { items.GetCount() }
                {
                    line += &format!(" results={n}");
                }
                if let Ok(items) = unsafe { open.GetSelectedItems() }
                    && let Ok(n) = unsafe { items.GetCount() }
                {
                    line += &format!(" selected={n}");
                    if let Ok(item) = unsafe { items.GetItemAt(0) }
                        && let Ok(p) = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }
                    {
                        line += &format!(" selected_path={}", text(p));
                    }
                }
            }
            if let Ok(item) = unsafe { dialog.GetCurrentSelection() }
                && let Ok(p) = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }
            {
                line += &format!(" current={}", text(p));
            }
            if let Ok(folder) = unsafe { dialog.GetFolder() }
                && let Ok(p) = unsafe { folder.GetDisplayName(SIGDN_FILESYSPATH) }
            {
                line += &format!(" folder={}", text(p));
            }
        }
        self.push(line);
        Ok(())
    }
    fn OnShareViolation(&self, _: Ref<IFileDialog>, item: Ref<IShellItem>) -> Result<FDE_SHAREVIOLATION_RESPONSE> {
        let name = item.ok().ok().and_then(|i| unsafe { i.GetDisplayName(SIGDN_FILESYSPATH) }.ok()).map(text).unwrap_or_default();
        self.push(format!("OnShareViolation {name}"));
        Ok(if name.ends_with("notepad.exe") {
            FDESVR_ACCEPT
        } else if name.ends_with("win.ini") {
            FDESVR_REFUSE
        } else {
            FDE_SHAREVIOLATION_RESPONSE::default()
        })
    }
    fn OnTypeChange(&self, dialog: Ref<IFileDialog>) -> Result<()> {
        let mut line = "OnTypeChange".to_string();
        if let Ok(dialog) = dialog.ok() {
            if let Ok(index) = unsafe { dialog.GetFileTypeIndex() } {
                line += &format!(" index={index}");
            }
            // A setter from the first type change, before the picker's update pipe exists.
            if let Ok(custom) = dialog.cast::<IFileDialogCustomize>() {
                let _ = unsafe { custom.SetControlState(19, CDCONTROLSTATEF(CDCS_VISIBLE as i32)) };
            }
        }
        self.push(line);
        Ok(())
    }
    fn OnOverwrite(&self, _: Ref<IFileDialog>, item: Ref<IShellItem>) -> Result<FDE_OVERWRITE_RESPONSE> {
        let name = item.ok().ok().and_then(|i| unsafe { i.GetDisplayName(SIGDN_FILESYSPATH) }.ok()).map(text).unwrap_or_default();
        self.push(format!("OnOverwrite {name}"));
        Ok(if name.ends_with("notepad.exe") {
            FDEOR_ACCEPT
        } else if name.ends_with("win.ini") {
            FDEOR_REFUSE
        } else {
            FDE_OVERWRITE_RESPONSE::default()
        })
    }
}

impl IFileDialogControlEvents_Impl for Sink_Impl {
    fn OnItemSelected(&self, custom: Ref<IFileDialogCustomize>, id: u32, item: u32) -> Result<()> {
        let mut line = format!("OnItemSelected id={id} item={item}");
        if let Ok(custom) = custom.ok()
            && let Ok(selected) = unsafe { custom.GetSelectedControlItem(id) }
        {
            line += &format!(" selected={selected}");
        }
        self.push(line);
        Ok(())
    }
    fn OnButtonClicked(&self, custom: Ref<IFileDialogCustomize>, id: u32) -> Result<()> {
        self.push(format!("OnButtonClicked id={id}"));
        if let Ok(custom) = custom.ok() {
            // What an app may do while its dialog is open: the picker must follow.
            unsafe {
                let _ = custom.SetCheckButtonState(11, true);
                let _ = custom.SetControlLabel(11, w!("set by app"));
                let _ = custom.SetControlItemState(12, 1, CDCONTROLSTATEF(CDCS_ENABLED as i32));
                // (a combo box refuses item text; a menu takes it)
                let _ = custom.SetControlItemText(15, 1, w!("menu renamed"));
                let _ = custom.SetSelectedControlItem(12, 2);
                // (after this the combo is hidden, and Windows' dialog refuses its item setters)
                let _ = custom.SetControlState(12, CDCONTROLSTATEF(0));
                let _ = custom.SetControlState(17, CDCONTROLSTATEF(CDCS_ENABLED as i32));
                let _ = custom.SetEditBoxText(14, w!("from the app"));
                // Items added and removed while the dialog is open.
                let _ = custom.AddControlItem(15, 3, w!("menu three"));
                let _ = custom.RemoveControlItem(15, 2);
                // A control added while the dialog is open, and made prominent.
                let _ = custom.AddPushButton(20, w!("added while open"));
                let _ = custom.MakeProminent(20);
                // A control with its own initial state, added while open (the AddControl frame
                // alone would reach the picker before its text).
                let _ = custom.AddEditBox(21, w!("added edit"));
                // The dialog's own words, name, types and options, changed while open.
                let _ = self.dialog.SetTitle(w!("Title changed"));
                let _ = self.dialog.SetOkButtonLabel(w!("Go"));
                let _ = self.dialog.SetFileName(w!("name from app.txt"));
                let _ = self.dialog.SetDefaultExtension(w!("md"));
                let filter = [COMDLG_FILTERSPEC { pszName: w!("One"), pszSpec: w!("*.one") }];
                // (Windows' dialog refuses SetFileTypes once Show has begun; SetFileTypeIndex
                // is allowed. The wrapper passes the error on and sends no update.)
                let file_types = self.dialog.SetFileTypes(&filter);
                self.push(format!("open SetFileTypes -> {file_types:?}"));
                let _ = self.dialog.SetFileTypeIndex(1);
                let _ = self.dialog.SetFileNameLabel(w!("Path changed"));
                if let Ok(d2) = self.dialog.cast::<IFileDialog2>() {
                    let _ = d2.SetCancelButtonLabel(w!("Dismiss changed"));
                }
                let open_options = self.dialog.SetOptions(FOS_FILEMUSTEXIST);
                self.push(format!("open SetOptions -> {open_options:?}"));
            }
            let window = self.dialog.cast::<IOleWindow>().ok().and_then(|w| unsafe { w.GetWindow().ok() }).map(|h| h.0 as isize).unwrap_or(0);
            self.push(format!("GetWindow -> {window}"));
            let checked = unsafe { custom.GetCheckButtonState(11) }.map(|b| b.as_bool()).unwrap_or(false);
            let state = unsafe { custom.GetControlState(12) }.map(|s| s.0).unwrap_or(-1);
            self.push(format!("OnButtonClicked after setters: checked={checked} combo_state={state}"));
        }
        Ok(())
    }
    fn OnCheckButtonToggled(&self, custom: Ref<IFileDialogCustomize>, id: u32, checked: WBOOL) -> Result<()> {
        let mut line = format!("OnCheckButtonToggled id={id} checked={}", checked.as_bool());
        if let Ok(custom) = custom.ok()
            && let Ok(now) = unsafe { custom.GetCheckButtonState(id) }
        {
            line += &format!(" read={}", now.as_bool());
        }
        self.push(line);
        Ok(())
    }
    fn OnControlActivating(&self, _: Ref<IFileDialogCustomize>, id: u32) -> Result<()> {
        self.push(format!("OnControlActivating id={id}"));
        Ok(())
    }
}

/// The setter calls an app can make after `Show` has started, with Windows' measured results:
/// `SetFolder` and `SetDefaultFolder` are accepted but do not change the open folder,
/// `SetSaveAsItem` and `SetOptions` are refused, and the property setters are accepted (they
/// affect the next Show, not the open window).
#[implement(IFileDialogEvents)]
struct RuntimeSink {
    log: Rc<RefCell<Vec<String>>>,
    changed: std::sync::atomic::AtomicBool,
}

impl RuntimeSink_Impl {
    fn push(&self, line: String) {
        self.log.borrow_mut().push(line);
    }
}

impl IFileDialogEvents_Impl for RuntimeSink_Impl {
    fn OnFileOk(&self, _: Ref<IFileDialog>) -> Result<()> {
        Ok(())
    }
    fn OnFolderChanging(&self, _: Ref<IFileDialog>, _: Ref<IShellItem>) -> Result<()> {
        Ok(())
    }
    fn OnFolderChange(&self, dialog: Ref<IFileDialog>) -> Result<()> {
        if self.changed.swap(true, std::sync::atomic::Ordering::Relaxed) {
            return Ok(());
        }
        let Ok(dialog) = dialog.ok() else { return Ok(()) };
        let path = |item: &IShellItem| {
            unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }.ok().map(|p| text(p)).unwrap_or_default()
        };
        let before = unsafe { dialog.GetFolder() }.ok().map(|i| path(&i)).unwrap_or_default();
        let other: IShellItem = unsafe { SHCreateItemFromParsingName(w!("C:\\Windows\\System32"), None)? };
        let set_folder = unsafe { dialog.SetFolder(&other) };
        let after = unsafe { dialog.GetFolder() }.ok().map(|i| path(&i)).unwrap_or_default();
        self.push(format!("runtime SetFolder -> {set_folder:?}, folder_before={before:?}, folder_after={after:?}"));
        let set_default = unsafe { dialog.SetDefaultFolder(&other) };
        self.push(format!("runtime SetDefaultFolder -> {set_default:?}"));
        if let Ok(save) = dialog.cast::<IFileSaveDialog>() {
            let file: IShellItem = unsafe { SHCreateItemFromParsingName(w!("C:\\Windows\\win.ini"), None)? };
            self.push(format!("runtime SetSaveAsItem -> {:?}", unsafe { save.SetSaveAsItem(&file) }));
            let mut raw: *mut c_void = std::ptr::null_mut();
            let list = unsafe {
                PSGetPropertyDescriptionListFromString(w!("prop:System.Title"), &IPropertyDescriptionList::IID, &mut raw)
                    .map(|()| IPropertyDescriptionList::from_raw(raw))
            };
            let list = list.map_err(|e| windows::core::Error::from(e.code()))?;
            self.push(format!("runtime SetCollectedProperties -> {:?}", unsafe { save.SetCollectedProperties(&list, false) }));
            let store = unsafe {
                let mut raw: *mut c_void = std::ptr::null_mut();
                PSCreateMemoryPropertyStore(&IPropertyStore::IID, &mut raw).map(|()| IPropertyStore::from_raw(raw))
            };
            let store = store.map_err(|e| windows::core::Error::from(e.code()))?;
            self.push(format!("runtime SetProperties -> {:?}", unsafe { save.SetProperties(&store) }));
        }
        self.push(format!("runtime SetOptions -> {:?}", unsafe { dialog.SetOptions(FOS_FILEMUSTEXIST) }));
        Ok(())
    }
    fn OnSelectionChange(&self, _: Ref<IFileDialog>) -> Result<()> {
        Ok(())
    }
    fn OnShareViolation(&self, _: Ref<IFileDialog>, _: Ref<IShellItem>) -> Result<FDE_SHAREVIOLATION_RESPONSE> {
        Ok(FDE_SHAREVIOLATION_RESPONSE::default())
    }
    fn OnTypeChange(&self, _: Ref<IFileDialog>) -> Result<()> {
        Ok(())
    }
    fn OnOverwrite(&self, _: Ref<IFileDialog>, _: Ref<IShellItem>) -> Result<FDE_OVERWRITE_RESPONSE> {
        Ok(FDE_OVERWRITE_RESPONSE::default())
    }
}

fn main() {
    // The DLL starts the "picker" by running this binary with `--pick <pipe>`.
    if std::env::args().any(|a| a == "--pick") {
        mock_picker::run();
        return;
    }
    match run_checks() {
        Ok(()) => println!("semantics: PASS"),
        Err(e) => {
            eprintln!("semantics: FAIL: {e:?}");
            std::process::exit(1);
        }
    }
}

fn run_checks() -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let dir = std::env::temp_dir().join(format!("rf-semantics-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    // (the shell answers the long path; `temp_dir` can arrive as its 8.3 name on CI)
    let dir = std::fs::canonicalize(&dir).map(|p| std::path::PathBuf::from(p.to_string_lossy().trim_start_matches(r"\\?\").to_string())).unwrap_or(dir);
    let _ = std::fs::remove_file(dir.join("request.json"));
    let _ = std::fs::remove_file(dir.join("updates.jsonl"));
    unsafe { std::env::set_var("RF_TEST_DIR", &dir) };

    // The DLL starts the picker beside this exe, named by the sidecar. This binary is both the
    // app and (re-run with `--pick`) the stand-in picker.
    let exe = std::env::current_exe()?;
    let exe_dir = exe.parent().expect("the test binary's folder");
    std::fs::write(exe_dir.join("rustyfiles-exe.txt"), exe.display().to_string())?;

    let mut f: *mut c_void = std::ptr::null_mut();
    let hr = unsafe { rustyfiles_dialog::DllGetClassObject(&FileOpenDialog as *const GUID, &IClassFactory::IID, &mut f) };
    assert!(hr.is_ok(), "class object: {hr:?}");
    let factory = unsafe { IClassFactory::from_raw(f) };
    let dialog: IFileDialog = unsafe { factory.CreateInstance::<Option<&IUnknown>, IFileDialog>(None)? };
    let custom: IFileDialogCustomize = dialog.cast()?;
    unsafe {
        dialog.SetTitle(w!("semantics"))?;
        let filters = [
            COMDLG_FILTERSPEC { pszName: w!("All"), pszSpec: w!("*.*") },
            COMDLG_FILTERSPEC { pszName: w!("Text"), pszSpec: w!("*.txt") },
        ];
        dialog.SetFileTypes(&filters)?;
        // (Windows' dialog refuses a setter for a control that does not exist, and keeps no
        // state for it; the wrapper must not invent one)
        assert!(custom.SetControlState(10, CDCONTROLSTATEF(CDCS_VISIBLE as i32)).is_err());
        custom.AddPushButton(10, w!("Button"))?;
        assert_eq!(
            custom.GetControlState(10).map(|s| s.0).unwrap_or(0),
            rustyfiles_dialog::proto::CDCS_ENABLEDVISIBLE as i32,
            "a refused pre-add state left nothing behind"
        );
        custom.AddCheckButton(11, w!("Check"), false)?;
        custom.AddComboBox(12)?;
        custom.AddControlItem(12, 1, w!("one"))?;
        custom.AddControlItem(12, 2, w!("two"))?;
        custom.SetSelectedControlItem(12, 1)?;
        custom.AddRadioButtonList(13)?;
        custom.AddControlItem(13, 1, w!("radio one"))?;
        custom.AddControlItem(13, 2, w!("radio two"))?;
        custom.SetSelectedControlItem(13, 2)?;
        custom.AddEditBox(14, w!("initial"))?;
        custom.AddMenu(15, w!("Menu"))?;
        custom.AddControlItem(15, 1, w!("menu one"))?;
        custom.AddControlItem(15, 2, w!("menu two"))?;
        custom.EnableOpenDropDown(16)?;
        custom.AddControlItem(16, 1, w!("drop one"))?;
        custom.AddControlItem(16, 2, w!("drop two"))?;
        custom.AddText(17, w!("a note"))?;
        custom.StartVisualGroup(30, w!("A group"))?;
        custom.AddPushButton(19, w!("Grouped"))?;
        custom.EndVisualGroup()?;
    }
    // The dialog's own words and options: carried in the request. The opening handlers change
    // them too (below), so these are the values before the first event.
    let dialog2: IFileDialog2 = dialog.cast()?;
    unsafe {
        dialog.SetOptions(FOS_FILEMUSTEXIST | FOS_STRICTFILETYPES)?;
        dialog.SetFileNameLabel(w!("Path"))?;
        dialog2.SetCancelButtonLabel(w!("Dismiss"))?;
        // (the starting folder, as an app's SetFolder gives it: the opening OnFolderChanging
        // names it, and the request must carry it)
        let folder: Vec<u16> = dir.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(folder.as_ptr()), None)?;
        dialog.SetFolder(&item)?;
    }
    // (the open drop-down is Windows' split Open button: the item it runs with is the selection
    // the app can read back)
    let log = Rc::new(RefCell::new(Vec::new()));
    let sink: IFileDialogEvents = Sink {
        log: log.clone(),
        dialog: dialog.clone(),
        deny_start: false,
        changed: std::sync::atomic::AtomicBool::new(false),
        close_start: false,
    }
    .into();
    let cookie = unsafe { dialog.Advise(&sink)? };
    let shown = unsafe { dialog.Show(None) };
    unsafe {
        let _ = dialog.Unadvise(cookie);
    }
    assert!(shown.is_ok(), "Show: {shown:?}");

    // What the app reads after OK.
    let edit = unsafe { custom.GetEditBoxText(14) }.map(|p| text(PWSTR(p))).unwrap_or_default();
    assert_eq!(edit, "typed", "the edit box's last text");
    let checked = unsafe { custom.GetCheckButtonState(11) }.map(|b| b.as_bool()).unwrap_or(false);
    assert!(checked, "the check state the user left");
    let selected = unsafe { custom.GetSelectedControlItem(12) }.unwrap_or(0);
    assert_eq!(selected, 2, "the combo selection the user left");
    let radio = unsafe { custom.GetSelectedControlItem(13) }.unwrap_or(0);
    assert_eq!(radio, 1, "the radio selection the user left");
    let drop = unsafe { custom.GetSelectedControlItem(16) }.unwrap_or(0);
    assert_eq!(drop, 2, "the open drop-down's chosen item is the selection the app reads back");
    let name = unsafe { dialog.GetFileName() }.map(text).unwrap_or_default();
    assert_eq!(name, "notepad.exe");

    let lines = log.borrow().join("\n");
    println!("{lines}");
    // Windows' opening order: the first file type (when the dialog has a type list), the folder
    // it is about to show, that folder change, then the (empty) selection.
    let event_lines: Vec<&str> = lines.lines().collect();
    let start = event_lines
        .iter()
        .position(|line| *line == "OnTypeChange index=1")
        .unwrap_or_else(|| panic!("the opening OnTypeChange: {lines}"));
    assert!(event_lines[start + 1].starts_with("OnFolderChanging folder="), "{lines}");
    assert!(event_lines[start + 2].starts_with("OnFolderChange folder="), "{lines}");
    assert!(
        event_lines[start + 3].starts_with("OnSelectionChange name=from folder change.txt results=0"),
        "the opening selection sees the name an earlier opening handler set: {lines}"
    );
    assert!(
        lines.contains(
            "OnSelectionChange name=notepad.exe results=1 selected=1 selected_path=C:\\Windows\\notepad.exe current=C:\\Windows\\notepad.exe folder=C:\\Windows"
        ),
        "the live getters answer the selection: {lines}"
    );
    assert!(lines.contains("OnButtonClicked id=10"), "{lines}");
    assert!(lines.contains("GetWindow -> 4660"), "the picker's window is what GetWindow answers: {lines}");
    assert!(lines.contains("OnButtonClicked after setters: checked=true combo_state=0"), "{lines}");
    assert!(lines.contains("OnCheckButtonToggled id=11 checked=true read=true"), "{lines}");
    assert!(lines.contains("OnItemSelected id=12 item=2 selected=2"), "{lines}");
    assert!(lines.contains("OnItemSelected id=13 item=1 selected=1"), "{lines}");
    assert!(lines.contains("OnItemSelected id=15 item=1"), "{lines}");
    assert!(!lines.contains("OnItemSelected id=15 item=1 selected="), "a menu keeps no selection: {lines}");
    assert!(!lines.contains("OnItemSelected id=16"), "the split Open button reports no OnItemSelected: {lines}");
    assert!(lines.contains("OnControlActivating id=14"), "{lines}");
    assert!(lines.contains("OnFolderChange folder=C:\\Windows\\System32"), "{lines}");
    assert!(lines.contains("OnFolderChanging folder=C:\\Windows"), "{lines}");
    assert!(lines.contains("OnFolderChanging folder=C:\\Windows\\System32"), "{lines}");
    assert!(lines.contains("OnOverwrite C:\\Windows\\notepad.exe"), "{lines}");
    assert!(lines.contains("OnOverwrite C:\\Windows\\win.ini"), "{lines}");
    assert!(lines.contains("OnShareViolation C:\\Windows\\notepad.exe"), "{lines}");
    assert!(lines.contains("OnShareViolation C:\\Windows\\win.ini"), "{lines}");
    assert!(lines.contains("OnTypeChange index=2"), "{lines}");
    assert!(lines.contains("OnFileOk result=C:\\Windows\\notepad.exe"), "{lines}");

    let req: Request = serde_json::from_slice(&std::fs::read(dir.join("request.json"))?).expect("request json");
    let kinds: Vec<ControlKind> = req.controls.iter().map(|c| c.kind).collect();
    assert_eq!(
        kinds,
        [
            ControlKind::PushButton,
            ControlKind::CheckButton,
            ControlKind::ComboBox,
            ControlKind::RadioButtonList,
            ControlKind::EditBox,
            ControlKind::Menu,
            ControlKind::DropDown,
            ControlKind::Text,
            ControlKind::GroupStart,
            ControlKind::PushButton,
            ControlKind::GroupEnd,
            ControlKind::PushButton,
        ],
        "the request carries every kind, in the app's order, and the control an opening handler added"
    );
    assert_eq!(req.controls.last().map(|c| c.id), Some(40), "the opening handler's AddPushButton");
    assert_eq!(req.controls[0].state, CDCS_VISIBLE, "a state set in the first OnFolderChange reaches the request");
    assert_eq!((req.controls[2].items.len(), req.controls[2].selected), (2, 1), "the combo's items and selection");
    assert_eq!((req.controls[3].items.len(), req.controls[3].selected), (2, 2), "the radio's items and selection");
    assert_eq!((req.controls[5].items.len(), req.controls[5].selected), (2, 0), "the menu's items, no selection");
    assert_eq!(
        (req.cancel_label.as_str(), req.file_name_label.as_str()),
        ("Dismiss from event", "Path from event"),
        "the opening handler's words for Cancel and the name field reach the picker"
    );
    assert_eq!(req.file_name, "from folder change.txt", "the opening handler's SetFileName reaches the picker");
    assert_eq!(req.filter_index, 2, "the opening handler's SetFileTypeIndex reaches the picker");
    assert_eq!(req.default_ext, "nb", "the opening handler's SetDefaultExtension reaches the picker");
    assert_eq!(req.folder.as_deref(), Some(dir.to_string_lossy().as_ref()), "the starting folder reaches the picker");
    assert_eq!(req.navigation_root, r"C:\Windows", "the opening handler's SetNavigationRoot reaches the picker");
    assert_eq!(req.places.len(), 1, "the opening handler's AddPlace reaches the picker: {:?}", req.places);
    assert_eq!(req.places[0].path, r"C:\Windows");
    assert!(req.options & rustyfiles_dialog::proto::FOS_FILEMUSTEXIST != 0, "FOS_FILEMUSTEXIST travels: {:#x}", req.options);
    assert!(req.options & rustyfiles_dialog::proto::FOS_STRICTFILETYPES != 0, "FOS_STRICTFILETYPES travels: {:#x}", req.options);
    assert!(
        req.options & rustyfiles_dialog::proto::FOS_FORCESHOWHIDDEN == 0,
        "Windows refuses SetOptions once Show has begun; the opening handler's call must not travel: {:#x}",
        req.options
    );
    assert!(lines.contains("set_options=Err("), "the opening SetOptions reports Windows' refusal: {lines}");
    assert!(req.live_events, "the DLL says it answers the picker's before-the-fact questions");
    assert!(req.has_filter, "the opening handler's SetFilter reaches the picker");

    let updates_text = updates_ready(&dir.join("updates.jsonl"));
    let updates: Vec<PickUpdate> = updates_text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    assert!(updates.contains(&PickUpdate::Checked { id: 11, checked: true }), "{updates_text}");
    assert!(updates.contains(&PickUpdate::ControlLabel { id: 11, label: "set by app".into() }), "{updates_text}");
    assert!(
        updates.iter().any(|u| matches!(u, PickUpdate::AddControl { control } if control.id == 10 && control.state == CDCS_VISIBLE)),
        "a state set in the first OnFolderChange reaches the picker: {updates_text}"
    );
    assert!(
        updates.iter().any(|u| matches!(u, PickUpdate::AddControl { control } if control.id == 19 && control.state == CDCS_VISIBLE)),
        "a state set in the first OnTypeChange reaches the picker: {updates_text}"
    );
    assert!(
        updates.iter().any(|u| matches!(u, PickUpdate::AddControl { control } if control.id == 40)),
        "a control added in the first OnFolderChange reaches the picker: {updates_text}"
    );
    assert!(updates.contains(&PickUpdate::ControlState { id: 12, state: 0 }), "{updates_text}");
    assert!(updates.contains(&PickUpdate::ControlState { id: 17, state: CDCS_ENABLED }), "a control hidden while open: {updates_text}");
    assert!(updates.contains(&PickUpdate::ItemState { id: 12, item: 1, state: CDCS_ENABLED }), "{updates_text}");
    assert!(updates.contains(&PickUpdate::ItemText { id: 15, item: 1, label: "menu renamed".into() }), "{updates_text}");
    assert!(updates.contains(&PickUpdate::Selected { id: 12, item: 2 }), "{updates_text}");
    assert!(updates.contains(&PickUpdate::Text { id: 14, text: "from the app".into() }), "{updates_text}");
    assert!(
        updates.iter().any(|u| matches!(u, PickUpdate::AddControl { control } if control.id == 20 && control.kind == ControlKind::PushButton)),
        "a control added while open: {updates_text}"
    );
    assert!(
        updates.iter().any(|u| matches!(u, PickUpdate::AddControl { control } if control.id == 21 && control.kind == ControlKind::EditBox)),
        "an edit box added while open: {updates_text}"
    );
    assert!(updates.contains(&PickUpdate::Text { id: 21, text: "added edit".into() }), "its initial text follows: {updates_text}");
    assert!(updates.contains(&PickUpdate::Prominent { id: 20 }), "{updates_text}");
    assert!(updates.contains(&PickUpdate::Title { title: "Title changed".into() }), "{updates_text}");
    assert!(updates.contains(&PickUpdate::OkLabel { label: "Go".into() }), "{updates_text}");
    assert!(updates.contains(&PickUpdate::FileName { name: "name from app.txt".into() }), "{updates_text}");
    assert!(updates.contains(&PickUpdate::DefaultExtension { ext: "md".into() }), "{updates_text}");
    assert!(updates.contains(&PickUpdate::FileTypeIndex { index: 1 }), "{updates_text}");
    assert!(updates.contains(&PickUpdate::CancelLabel { label: "Dismiss changed".into() }), "{updates_text}");
    assert!(updates.contains(&PickUpdate::FileNameLabel { label: "Path changed".into() }), "{updates_text}");
    assert!(
        !updates.iter().any(|u| matches!(u, PickUpdate::Options { .. })),
        "Windows refuses SetOptions while open, so the picker is not told: {updates_text}"
    );
    assert!(
        updates.contains(&PickUpdate::FolderChangingAnswer { folder: r"C:\Windows".into(), allow: true }),
        "a folder change the app allows: {updates_text}"
    );
    assert!(
        updates.contains(&PickUpdate::FolderChangingAnswer { folder: r"C:\Windows\System32".into(), allow: false }),
        "a folder change the app refuses (S_FALSE): {updates_text}"
    );
    assert!(
        updates.contains(&PickUpdate::OverwriteAnswer { path: r"C:\Windows\notepad.exe".into(), answer: DialogAnswer::Accept }),
        "the app accepts overwriting: {updates_text}"
    );
    assert!(
        updates.contains(&PickUpdate::OverwriteAnswer { path: r"C:\Windows\win.ini".into(), answer: DialogAnswer::Refuse }),
        "the app refuses overwriting: {updates_text}"
    );
    assert!(
        updates.contains(&PickUpdate::FileOkAnswer { path: r"C:\Windows\notepad.exe".into(), allow: true }),
        "OnFileOk before the create question: {updates_text}"
    );
    assert!(
        updates.contains(&PickUpdate::ShareViolationAnswer {
            path: r"C:\Windows\notepad.exe".into(),
            answer: DialogAnswer::Accept
        }),
        "the app accepts a sharing violation: {updates_text}"
    );
    assert!(
        updates
            .contains(&PickUpdate::ShareViolationAnswer { path: r"C:\Windows\win.ini".into(), answer: DialogAnswer::Refuse }),
        "the app refuses a sharing violation: {updates_text}"
    );
    assert!(
        updates.contains(&PickUpdate::FilterAnswer {
            folder: r"C:\Windows".into(),
            hidden: vec![r"C:\Windows\win.ini".into()],
        }),
        "the app's filter hides win.ini: {updates_text}"
    );
    let menu_items = updates
        .iter()
        .rev()
        .find_map(|u| match u {
            PickUpdate::Items { id: 15, items } => Some(items.iter().map(|i| i.id).collect::<Vec<_>>()),
            _ => None,
        })
        .expect("items updates");
    assert_eq!(menu_items, [1, 3], "an item added and another removed while open: {updates_text}");

    // A dialog with no file type list gets no OnTypeChange at the opening, as Windows' dialog.
    let mut raw: *mut c_void = std::ptr::null_mut();
    let hr = unsafe { rustyfiles_dialog::DllGetClassObject(&FileSaveDialog as *const GUID, &IClassFactory::IID, &mut raw) };
    assert!(hr.is_ok(), "save class object: {hr:?}");
    let save_factory = unsafe { IClassFactory::from_raw(raw) };
    let save_dialog: IFileDialog = unsafe { save_factory.CreateInstance::<Option<&IUnknown>, IFileDialog>(None)? };
    unsafe {
        let folder: Vec<u16> = dir.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(folder.as_ptr()), None)?;
        save_dialog.SetFolder(&item)?;
    }
    let save_log = Rc::new(RefCell::new(Vec::new()));
    let save_sink: IFileDialogEvents = Sink {
        log: save_log.clone(),
        dialog: save_dialog.clone(),
        deny_start: false,
        changed: std::sync::atomic::AtomicBool::new(false),
        close_start: false,
    }
    .into();
    let save_cookie = unsafe { save_dialog.Advise(&save_sink)? };
    unsafe { std::env::set_var("RF_TEST_CANCEL", "1") };
    let save_shown = unsafe { save_dialog.Show(None) };
    unsafe { std::env::remove_var("RF_TEST_CANCEL") };
    unsafe {
        let _ = save_dialog.Unadvise(save_cookie);
    }
    assert_eq!(
        save_shown.expect_err("the stand-in picker cancels").code(),
        ERROR_CANCELLED.to_hresult()
    );
    let save_lines = save_log.borrow().join("\n");
    assert!(!save_lines.contains("OnTypeChange"), "no type list, no opening type change: {save_lines}");
    let save_events: Vec<&str> = save_lines.lines().collect();
    let folder_at = save_events
        .iter()
        .position(|line| line.starts_with("OnFolderChanging folder="))
        .unwrap_or_else(|| panic!("the opening folder check: {save_lines}"));
    assert!(save_events[folder_at + 1].starts_with("OnFolderChange folder="), "{save_lines}");
    assert!(save_events[folder_at + 2].starts_with("OnSelectionChange "), "{save_lines}");

    // The app refuses the starting folder: Windows' dialog does not open, and Show answers
    // ERROR_CANCELLED without the picker being shown.
    let denied_dialog: IFileDialog = unsafe { factory.CreateInstance::<Option<&IUnknown>, IFileDialog>(None)? };
    unsafe {
        let folder: Vec<u16> = dir.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(folder.as_ptr()), None)?;
        denied_dialog.SetFolder(&item)?;
    }
    let denied_log = Rc::new(RefCell::new(Vec::new()));
    let denied_sink: IFileDialogEvents = Sink {
        log: denied_log.clone(),
        dialog: denied_dialog.clone(),
        deny_start: true,
        changed: std::sync::atomic::AtomicBool::new(false),
        close_start: false,
    }
    .into();
    let denied_cookie = unsafe { denied_dialog.Advise(&denied_sink)? };
    let denied = unsafe { denied_dialog.Show(None) };
    unsafe {
        let _ = denied_dialog.Unadvise(denied_cookie);
    }
    assert_eq!(
        denied.expect_err("a refused starting folder cancels Show").code(),
        ERROR_CANCELLED.to_hresult()
    );
    let denied_lines = denied_log.borrow().join("\n");
    assert!(
        denied_lines.lines().last().is_some_and(|line| line.starts_with("OnFolderChanging folder=")),
        "the refusal is the last opening event: {denied_lines}"
    );
    assert!(!denied_lines.contains("OnFolderChange"), "a refused folder is never entered: {denied_lines}");

    // Close from an opening handler: Show answers that HRESULT and no picker appears. The
    // opening sequence stops there (no OnSelectionChange after Close).
    let closing_dialog: IFileDialog = unsafe { factory.CreateInstance::<Option<&IUnknown>, IFileDialog>(None)? };
    unsafe {
        let folder: Vec<u16> = dir.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(folder.as_ptr()), None)?;
        closing_dialog.SetFolder(&item)?;
    }
    let closing_log = Rc::new(RefCell::new(Vec::new()));
    let closing_sink: IFileDialogEvents = Sink {
        log: closing_log.clone(),
        dialog: closing_dialog.clone(),
        deny_start: false,
        changed: std::sync::atomic::AtomicBool::new(false),
        close_start: true,
    }
    .into();
    let closing_cookie = unsafe { closing_dialog.Advise(&closing_sink)? };
    let closed = unsafe { closing_dialog.Show(None) };
    unsafe {
        let _ = closing_dialog.Unadvise(closing_cookie);
    }
    assert_eq!(
        closed.expect_err("Close ends Show with its HRESULT").code(),
        ERROR_CANCELLED.to_hresult()
    );
    let closing_lines = closing_log.borrow().join("\n");
    assert!(closing_lines.contains("OnFolderChange"), "{closing_lines}");
    assert!(!closing_lines.contains("OnSelectionChange"), "no opening event follows Close: {closing_lines}");

    // A second Show on the same object starts from its own request, not the first answer.
    let again_dialog: IFileDialog = unsafe { factory.CreateInstance::<Option<&IUnknown>, IFileDialog>(None)? };
    unsafe {
        let folder: Vec<u16> = dir.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(folder.as_ptr()), None)?;
        again_dialog.SetFolder(&item)?;
    }
    let again_log = Rc::new(RefCell::new(Vec::new()));
    let again_sink: IFileDialogEvents = Sink {
        log: again_log.clone(),
        dialog: again_dialog.clone(),
        deny_start: false,
        changed: std::sync::atomic::AtomicBool::new(false),
        close_start: false,
    }
    .into();
    let again_cookie = unsafe { again_dialog.Advise(&again_sink)? };
    let first = unsafe { again_dialog.Show(None) };
    let second = unsafe { again_dialog.Show(None) };
    unsafe {
        let _ = again_dialog.Unadvise(again_cookie);
    }
    assert!(first.is_ok() && second.is_ok(), "both Shows: {first:?} {second:?}");
    let opening_folder = format!("OnFolderChange folder={}", dir.to_string_lossy());
    let opening_count = again_log.borrow().iter().filter(|line| line.starts_with(&opening_folder)).count();
    assert_eq!(opening_count, 2, "each Show opens in its own folder, not the first answer's: {:?}", again_log.borrow());

    // The setters that are not live UI updates: after Show has started Windows accepts SetFolder
    // and SetDefaultFolder without changing the open folder, refuses SetSaveAsItem and SetOptions,
    // and accepts the property setters for a later Show.
    let runtime_dialog: IFileDialog = unsafe { save_factory.CreateInstance::<Option<&IUnknown>, IFileDialog>(None)? };
    unsafe {
        let folder: Vec<u16> = dir.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(folder.as_ptr()), None)?;
        runtime_dialog.SetFolder(&item)?;
    }
    let runtime_log = Rc::new(RefCell::new(Vec::new()));
    let runtime_sink: IFileDialogEvents =
        RuntimeSink { log: runtime_log.clone(), changed: std::sync::atomic::AtomicBool::new(false) }.into();
    let runtime_cookie = unsafe { runtime_dialog.Advise(&runtime_sink)? };
    unsafe { std::env::set_var("RF_TEST_CANCEL", "1") };
    let runtime_shown = unsafe { runtime_dialog.Show(None) };
    unsafe { std::env::remove_var("RF_TEST_CANCEL") };
    unsafe {
        let _ = runtime_dialog.Unadvise(runtime_cookie);
    }
    assert_eq!(
        runtime_shown.expect_err("the stand-in picker cancels").code(),
        ERROR_CANCELLED.to_hresult()
    );
    let runtime_lines = runtime_log.borrow().join("\n");
    assert!(runtime_lines.contains("runtime SetFolder -> Ok(())"), "{runtime_lines}");
    assert!(
        runtime_lines.contains(&format!("folder_before={:?}", dir.to_string_lossy())),
        "{runtime_lines}"
    );
    assert!(
        runtime_lines.contains(&format!("folder_after={:?}", dir.to_string_lossy())),
        "SetFolder does not change the folder on screen: {runtime_lines}"
    );
    assert!(runtime_lines.contains("runtime SetDefaultFolder -> Ok(())"), "{runtime_lines}");
    assert!(runtime_lines.contains("runtime SetSaveAsItem -> Err("), "{runtime_lines}");
    assert!(runtime_lines.contains("runtime SetCollectedProperties -> Ok(())"), "{runtime_lines}");
    assert!(runtime_lines.contains("runtime SetProperties -> Ok(())"), "{runtime_lines}");
    assert!(runtime_lines.contains("runtime SetOptions -> Err("), "{runtime_lines}");

    // The Save create question's early `OnFileOk` is the app's only one: the pick's folder is
    // told before it (issue 1107), and the answer's `file_ok` keeps `Show` from asking again.
    let early_dialog: IFileDialog = unsafe { save_factory.CreateInstance::<Option<&IUnknown>, IFileDialog>(None)? };
    let early_log = Rc::new(RefCell::new(Vec::new()));
    let early_sink: IFileDialogEvents = Sink {
        log: early_log.clone(),
        dialog: early_dialog.clone(),
        deny_start: false,
        changed: std::sync::atomic::AtomicBool::new(false),
        close_start: false,
    }
    .into();
    let early_cookie = unsafe { early_dialog.Advise(&early_sink)? };
    unsafe { std::env::set_var("RF_TEST_FILE_OK", "1") };
    let early_shown = unsafe { early_dialog.Show(None) };
    unsafe { std::env::remove_var("RF_TEST_FILE_OK") };
    unsafe {
        let _ = early_dialog.Unadvise(early_cookie);
    }
    early_shown.expect("the app accepted the create question's ask");
    let early_lines: Vec<String> = early_log.borrow().clone();
    let at = early_lines
        .iter()
        .position(|line| line.starts_with("OnFileOk"))
        .unwrap_or_else(|| panic!("the early OnFileOk: {early_lines:?}"));
    assert_eq!(
        early_lines[at - 1],
        r"OnFolderChanging folder=C:\Windows",
        "the pick's folder is told before OnFileOk: {early_lines:?}"
    );
    assert_eq!(
        early_lines.iter().filter(|line| line.starts_with("OnFileOk")).count(),
        1,
        "the answer's file_ok keeps Show from asking OnFileOk a second time: {early_lines:?}"
    );

    println!("semantics: PASS");

    // The user closes the dialog instead: Show answers ERROR_CANCELLED.
    let dialog: IFileDialog = unsafe { factory.CreateInstance::<Option<&IUnknown>, IFileDialog>(None)? };
    unsafe { std::env::set_var("RF_TEST_CANCEL", "1") };
    let cancelled = unsafe { dialog.Show(None) };
    unsafe { std::env::remove_var("RF_TEST_CANCEL") };
    let err = cancelled.expect_err("a cancelled dialog answers an error");
    assert_eq!(err.code(), ERROR_CANCELLED.to_hresult(), "Show answers ERROR_CANCELLED");
    println!("semantics: cancel path PASS");
    Ok(())
}

/// The mock picker writes its updates from a thread of its own; wait for the last of them.
fn updates_ready(path: &std::path::Path) -> String {
    let start = std::time::Instant::now();
    loop {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if (text.contains(r#""update":"prominent""#)
            && text.contains(r#""update":"items""#)
            && text.contains(r#""update":"selected""#)
            && text.contains(r#""update":"share_violation_answer""#)
            && text.contains(r#""update":"filter_answer""#))
            || start.elapsed() > std::time::Duration::from_secs(5)
        {
            return text;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}
