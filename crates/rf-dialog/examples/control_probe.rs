//! A small client for the Open dialog: adds one control of every kind `IFileDialogCustomize`
//! offers and prints every event the app is told about. It is how the picker's custom controls
//! are checked; `--registered` gets the class from the user's HKCU registration, as another app
//! does, while the default serves this build's DLL in-process.
//!
//! `cargo run --release -p rf-dialog --example control_probe`

use std::ffi::c_void;

use windows::core::{GUID, IUnknown, Interface, PCWSTR, Ref, Result, s, w};
use windows::Win32::Foundation::{E_FAIL, ERROR_CANCELLED, HWND, PROPERTYKEY, S_FALSE};
use windows::Win32::Storage::EnhancedStorage::PKEY_Title;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear, PropVariantToString};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemAlloc, IClassFactory, IBindCtx,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Ole::IOleWindow;
use windows::Win32::System::Variant::{VT_LPWSTR, VT_UI4};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, DPI_AWARENESS_CONTEXT_UNAWARE, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::PropertiesSystem::{
    GPS_DEFAULT, IPropertyDescriptionList, IPropertyStore, PSCreateMemoryPropertyStore, PSGetPropertyDescriptionListFromString,
    PSGetPropertyKeyFromName, SHGetPropertyStoreFromParsingName,
};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, CDCONTROLSTATEF, FDAP_BOTTOM, FDAP_TOP, FDE_OVERWRITE_RESPONSE,
    FDE_SHAREVIOLATION_RESPONSE, FDEOR_ACCEPT, FDEOR_REFUSE, FDESVR_ACCEPT, FDESVR_REFUSE,
    FILEOPENDIALOGOPTIONS, FOS_ALLOWMULTISELECT, FOS_CREATEPROMPT, FOS_FILEMUSTEXIST,
    FOS_FORCEFILESYSTEM, FOS_FORCEPREVIEWPANEON, FOS_FORCESHOWHIDDEN, FOS_HIDEPINNEDPLACES,
    FOS_NODEREFERENCELINKS, FOS_NOREADONLYRETURN, FOS_NOTESTFILECREATE, FOS_NOVALIDATE,
    FOS_OVERWRITEPROMPT, FOS_PICKFOLDERS, FOS_SHAREAWARE, FOS_STRICTFILETYPES, FileOpenDialog,
    FileSaveDialog, IEnumShellItems, IFileDialog, IFileDialog2, IFileDialogControlEvents,
    IFileDialogControlEvents_Impl, IFileDialogCustomize, IFileDialogEvents, IFileDialogEvents_Impl,
    IFileOpenDialog, IFileOperationProgressSink, IFileSaveDialog, IShellItem, IShellItemFilter,
    IShellItemFilter_Impl, SHCreateItemFromParsingName, SIGDN_DESKTOPABSOLUTEPARSING,
    SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY,
};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsWindow};
use windows_core::{BOOL as WBOOL, implement};

type DllGetClassObjectFn = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> windows::core::HRESULT;

/// Windows' own FileOpenDialog, straight from comdlg32.dll: the reference the picker is compared with.
/// The item at a chain of shown names under This PC (`moto edge 60 pro|内部共享存储空间`), the
/// way an app that started from a device item would pass it to `SetFolder`. Some of these
/// items have a desktop-absolute parsing name that `SHCreateItemFromParsingName` does not take
/// back; walking the shell's own children does.
fn device_item(chain: &str) -> Result<IShellItem> {
    let pc = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
    let wide: Vec<u16> = pc.encode_utf16().chain(std::iter::once(0)).collect();
    let mut item: IShellItem = unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }?;
    for name in chain.split('|').map(str::trim).filter(|n| !n.is_empty()) {
        let en: IEnumShellItems = unsafe { item.BindToHandler(None, &BHID_EnumItems)? };
        let mut found = None;
        loop {
            let mut buf: [Option<IShellItem>; 32] = Default::default();
            let mut got = 0u32;
            let _ = unsafe { en.Next(&mut buf, Some(&mut got)) };
            if got == 0 {
                break;
            }
            for child in buf.into_iter().flatten() {
                let shown_ptr = unsafe { child.GetDisplayName(SIGDN_NORMALDISPLAY) }?;
                let shown = unsafe { shown_ptr.to_string() }?;
                if shown.eq_ignore_ascii_case(name) {
                    found = Some(child);
                    break;
                }
            }
            if found.is_some() {
                break;
            }
        }
        item = found.ok_or_else(|| windows::core::Error::from_hresult(E_FAIL))?;
    }
    Ok(item)
}

fn native_dialog(save: bool) -> Result<IFileDialog> {
    let clsid = if save { FileSaveDialog } else { FileOpenDialog };
    unsafe {
        let lib = LoadLibraryW(w!("comdlg32.dll"))?;
        let f = GetProcAddress(lib, s!("DllGetClassObject")).ok_or_else(|| windows::core::Error::from(E_FAIL))?;
        let f: DllGetClassObjectFn = std::mem::transmute(f);
        let mut factory: *mut c_void = std::ptr::null_mut();
        f(&clsid as *const GUID, &IClassFactory::IID, &mut factory).ok()?;
        let factory = IClassFactory::from_raw(factory);
        factory.CreateInstance::<Option<&IUnknown>, IFileDialog>(None)
    }
}

#[implement(IFileDialogEvents, IFileDialogControlEvents)]
struct Sink {
    /// `--deny-nav`: say no to every folder change (`OnFolderChanging` returns S_FALSE).
    deny_nav: bool,
    /// `--deny-nav-after=N`: allow the first N folder changes, say no from there on (a gate on
    /// Back after one navigation).
    deny_after: Option<usize>,
    nav_count: std::sync::atomic::AtomicUsize,
    /// `--add-edit`: pressing the button adds an edit box while the dialog is open.
    add_edit: bool,
    /// `--filter-on-button`: pressing the button calls `SetFilter` while the dialog is open.
    filter_on_button: bool,
    /// `--refuse-ok`: `OnFileOk` answers S_FALSE (the app will not take this pick).
    refuse_ok: bool,
    /// `--change-dialog`: pressing the button changes the dialog's title, button words, name,
    /// default extension and file type while it is open (the picker must follow).
    change_dialog: bool,
    /// `--close-on-button`: pressing the button closes the dialog with `ERROR_CANCELLED`.
    close_on_button: bool,
    /// `--runtime-setters`: pressing the button calls the setters that have no live UI yet and
    /// prints their HRESULTs and the getters after them.
    runtime_setters: bool,
    /// `--runtime-on-open`: the same probe in `OnFolderChange`, after `Show` has started (no
    /// button click; used to compare the wrapper with Windows' dialog deterministically).
    runtime_on_open: bool,
    /// `--probe-window`: log what `IOleWindow::GetWindow` answers in `OnSelectionChange`, with
    /// its process and whether it is a live window.
    probe_window: bool,
    /// `--probe-folder`: log the current folder's names in `OnFolderChange` (diagnostic for the
    /// previous-versions navigation Windows' dialog performs in place).
    probe_folder: bool,
}

impl IFileDialogEvents_Impl for Sink_Impl {
    fn OnFileOk(&self, _: Ref<IFileDialog>) -> Result<()> {
        println!("event OnFileOk");
        if self.refuse_ok {
            return Err(windows::core::Error::from_hresult(S_FALSE));
        }
        Ok(())
    }
    fn OnFolderChanging(&self, _: Ref<IFileDialog>, _: Ref<IShellItem>) -> Result<()> {
        println!("event OnFolderChanging");
        let n = self.nav_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if self.deny_nav || self.deny_after.is_some_and(|k| n >= k) {
            return Err(windows::core::Error::from_hresult(S_FALSE));
        }
        Ok(())
    }
    fn OnFolderChange(&self, dialog: Ref<IFileDialog>) -> Result<()> {
        println!("event OnFolderChange");
        if self.runtime_on_open
            && let Ok(d) = dialog.ok()
            && let Ok(custom) = d.cast::<IFileDialogCustomize>()
        {
            probe_runtime_setters(&custom);
        }
        if self.probe_folder
            && let Ok(d) = dialog.ok()
            && let Ok(folder) = unsafe { d.GetFolder() }
        {
            let name = |sigdn| {
                unsafe { folder.GetDisplayName(sigdn) }
                    .ok()
                    .map(|p| unsafe { p.to_string() }.unwrap_or_default())
            };
            println!(
                "folder display={:?} parsing={:?} path={:?}",
                name(SIGDN_NORMALDISPLAY),
                name(SIGDN_DESKTOPABSOLUTEPARSING),
                name(SIGDN_FILESYSPATH)
            );
        }
        Ok(())
    }
    fn OnSelectionChange(&self, dialog: Ref<IFileDialog>) -> Result<()> {
        let mut name = String::new();
        let mut count = 0u32;
        if let Ok(dialog) = dialog.ok() {
            if let Ok(p) = unsafe { dialog.GetFileName() } {
                name = unsafe { p.to_string() }.unwrap_or_default();
            }
            if let Ok(open) = dialog.cast::<IFileOpenDialog>()
                && let Ok(items) = unsafe { open.GetResults() }
                && let Ok(n) = unsafe { items.GetCount() }
            {
                count = n;
            }
        }
        println!("event OnSelectionChange name={name:?} results={count}");
        if self.probe_window
            && let Ok(d) = dialog.ok()
            && let Ok(ole) = d.cast::<IOleWindow>()
            && let Ok(h) = unsafe { ole.GetWindow() }
        {
            let mut pid = 0u32;
            let tid = unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
            let live = unsafe { IsWindow(Some(h)) }.as_bool();
            println!(
                "window hwnd={} pid={pid} thread={tid} live={live}",
                h.0 as isize
            );
        }
        Ok(())
    }
    fn OnShareViolation(&self, _: Ref<IFileDialog>, item: Ref<IShellItem>) -> Result<FDE_SHAREVIOLATION_RESPONSE> {
        let name = item
            .ok()
            .ok()
            .and_then(|i| unsafe { i.GetDisplayName(SIGDN_FILESYSPATH) }.ok())
            .map(|p| unsafe { p.to_string() }.unwrap_or_default())
            .unwrap_or_default();
        println!("event OnShareViolation {name}");
        Ok(if name.ends_with("notepad.exe") || name.ends_with("explorer.exe") {
            FDESVR_ACCEPT
        } else if name.ends_with("win.ini") {
            FDESVR_REFUSE
        } else {
            FDE_SHAREVIOLATION_RESPONSE::default()
        })
    }
    fn OnTypeChange(&self, _: Ref<IFileDialog>) -> Result<()> {
        println!("event OnTypeChange");
        Ok(())
    }
    fn OnOverwrite(&self, _: Ref<IFileDialog>, item: Ref<IShellItem>) -> Result<FDE_OVERWRITE_RESPONSE> {
        let name = item
            .ok()
            .ok()
            .and_then(|i| unsafe { i.GetDisplayName(SIGDN_FILESYSPATH) }.ok())
            .map(|p| unsafe { p.to_string() }.unwrap_or_default())
            .unwrap_or_default();
        println!("event OnOverwrite {name}");
        Ok(if name.ends_with("notepad.exe") || name.ends_with("explorer.exe") {
            FDEOR_ACCEPT
        } else if name.ends_with("win.ini") {
            FDEOR_REFUSE
        } else {
            FDE_OVERWRITE_RESPONSE::default()
        })
    }
}

impl IFileDialogControlEvents_Impl for Sink_Impl {
    fn OnItemSelected(&self, _: Ref<IFileDialogCustomize>, id: u32, item: u32) -> Result<()> {
        println!("event OnItemSelected id={id} item={item}");
        Ok(())
    }
    fn OnButtonClicked(&self, custom: Ref<IFileDialogCustomize>, id: u32) -> Result<()> {
        println!("event OnButtonClicked id={id}");
        // The app changing its own controls while the dialog is open: the picker must follow.
        if id == 10
            && let Ok(custom) = custom.ok()
        {
            unsafe {
                let _ = custom.SetCheckButtonState(11, true);
                let _ = custom.SetControlLabel(11, w!("Check (turned on by the app)"));
                let _ = custom.SetControlState(12, CDCONTROLSTATEF(0));
                // (`--add-edit`: a control that did not exist when the window was built)
                if self.add_edit {
                    let _ = custom.AddEditBox(21, w!("added while open"));
                }
                // (`--filter-on-button`: SetFilter while the dialog is already open; the filter of
                // `--hide=` / `--hide-all`, else one that hides every item)
                if self.filter_on_button
                    && let Ok(dialog) = custom.cast::<IFileDialog>()
                {
                    let filter: IShellItemFilter = probe_filter().unwrap_or_else(|| HideAll.into());
                    let _ = dialog.SetFilter(&filter);
                }
                if self.change_dialog
                    && let Ok(dialog) = custom.cast::<IFileDialog>()
                {
                    println!("change SetTitle -> {:?}", dialog.SetTitle(w!("Title changed by app")));
                    println!("change SetOkButtonLabel -> {:?}", dialog.SetOkButtonLabel(w!("Changed")));
                    println!("change SetFileName -> {:?}", dialog.SetFileName(w!("runtime-name")));
                    println!("change SetDefaultExtension -> {:?}", dialog.SetDefaultExtension(w!("txt")));
                    println!("change SetFileTypeIndex -> {:?}", dialog.SetFileTypeIndex(2));
                }
                if self.close_on_button
                    && let Ok(dialog) = custom.cast::<IFileDialog>()
                {
                    let _ = dialog.Close(ERROR_CANCELLED.to_hresult());
                }
                if self.runtime_setters {
                    probe_runtime_setters(&custom);
                }
            }
        }
        Ok(())
    }
    fn OnCheckButtonToggled(&self, _: Ref<IFileDialogCustomize>, id: u32, checked: WBOOL) -> Result<()> {
        println!("event OnCheckButtonToggled id={id} checked={}", checked.as_bool());
        Ok(())
    }
    fn OnControlActivating(&self, _: Ref<IFileDialogCustomize>, id: u32) -> Result<()> {
        println!("event OnControlActivating id={id}");
        Ok(())
    }
}

fn name(p: PCWSTR) -> String {
    unsafe { p.to_string() }.unwrap_or_default()
}

/// The setters a dialog can receive while `Show` is running, with their HRESULTs and the state
/// each leaves behind. `--runtime-folder`, `--runtime-default` and `--runtime-save-item` choose
/// the items; the defaults are folders and a file every Windows has.
fn probe_runtime_setters(custom: &IFileDialogCustomize) {
    let Ok(dialog) = custom.cast::<IFileDialog>() else { return };
    let arg = |key: &str| std::env::args().skip(1).find_map(|a| a.strip_prefix(key).map(str::to_string));
    let folder = arg("--runtime-folder=").or_else(|| std::env::var_os("SystemRoot").map(|p| p.to_string_lossy().into_owned())).unwrap_or_else(|| r"C:\Windows".into());
    let default = arg("--runtime-default=").unwrap_or_else(|| folder.clone());
    let save_item = arg("--runtime-save-item=").unwrap_or_else(|| format!(r"{}\notepad.exe", folder));
    let item = |path: &str| -> Result<IShellItem> {
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>) }
    };
    let state = |label: &str| {
        let f = unsafe { dialog.GetFolder() }
            .ok()
            .and_then(|i| unsafe { i.GetDisplayName(SIGDN_FILESYSPATH) }.ok())
            .map(|p| name(PCWSTR(p.0 as *const u16)))
            .unwrap_or_default();
        let n = unsafe { dialog.GetFileName() }.map(|p| name(PCWSTR(p.0 as *const u16))).unwrap_or_default();
        let o = unsafe { dialog.GetOptions() }.unwrap_or_default();
        println!("runtime {label}: folder={f:?} name={n:?} options={:#x}", o.0);
    };
    println!("runtime: probes at {folder:?}, default {default:?}, save item {save_item:?}");
    let f = item(&folder);
    println!("runtime SetFolder -> {:?}", f.as_ref().map_err(Clone::clone).and_then(|i| unsafe { dialog.SetFolder(i) }));
    state("after SetFolder");
    let specs = [COMDLG_FILTERSPEC { pszName: w!("Runtime text"), pszSpec: w!("*.txt") }];
    println!("runtime SetFileTypes -> {:?}", unsafe { dialog.SetFileTypes(&specs) });
    let d = item(&default);
    println!("runtime SetDefaultFolder -> {:?}", d.as_ref().map_err(Clone::clone).and_then(|i| unsafe { dialog.SetDefaultFolder(i) }));
    state("after SetDefaultFolder");
    match dialog.cast::<IFileSaveDialog>() {
        Ok(save) => {
            let i = item(&save_item);
            println!("runtime SetSaveAsItem -> {:?}", i.as_ref().map_err(Clone::clone).and_then(|i| unsafe { save.SetSaveAsItem(i) }));
            state("after SetSaveAsItem");
            let list = unsafe {
                let mut raw: *mut c_void = std::ptr::null_mut();
                PSGetPropertyDescriptionListFromString(w!("prop:System.Title"), &IPropertyDescriptionList::IID, &mut raw).map(|()| IPropertyDescriptionList::from_raw(raw))
            };
            println!("runtime SetCollectedProperties -> {:?}", list.as_ref().map_err(Clone::clone).and_then(|l| unsafe { save.SetCollectedProperties(l, false) }));
            let store = unsafe { title_store("runtime title") };
            println!("runtime SetProperties -> {:?}", store.as_ref().map_err(Clone::clone).and_then(|s| unsafe { save.SetProperties(s) }));
            state("after SetSaveAsItem/properties");
        }
        Err(e) => println!("runtime save setters: not a save dialog ({e:?})"),
    }
    let before = unsafe { dialog.GetOptions() }.unwrap_or_default();
    let after = FILEOPENDIALOGOPTIONS(before.0 | FOS_FORCESHOWHIDDEN.0);
    println!("runtime SetOptions -> {:?}", unsafe { dialog.SetOptions(after) });
    state("after SetOptions");
}

/// `--hide-all`: an `IShellItemFilter` that hides every item, so the filter's effect is plain
/// on a screenshot. `--hide=<name>` hides the item with that file name (a filter among others).
#[implement(IShellItemFilter)]
struct HideAll;

impl IShellItemFilter_Impl for HideAll_Impl {
    fn IncludeItem(&self, _: Ref<IShellItem>) -> Result<()> {
        Err(windows::core::Error::from_hresult(S_FALSE))
    }
    fn GetEnumFlagsForItem(&self, _: Ref<IShellItem>) -> Result<u32> {
        Ok(0)
    }
}

#[implement(IShellItemFilter)]
struct HideName(String);

impl IShellItemFilter_Impl for HideName_Impl {
    fn IncludeItem(&self, item: Ref<IShellItem>) -> Result<()> {
        let hidden = item
            .ok()
            .ok()
            .and_then(|i| unsafe { i.GetDisplayName(SIGDN_FILESYSPATH) }.ok())
            .map(|p| name(PCWSTR(p.0 as *const u16)))
            .is_some_and(|p| std::path::Path::new(&p).file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(&self.0)));
        if hidden { Err(windows::core::Error::from_hresult(S_FALSE)) } else { Ok(()) }
    }
    fn GetEnumFlagsForItem(&self, _: Ref<IShellItem>) -> Result<u32> {
        Ok(0)
    }
}

/// The filter the flags ask for (`--hide-all`, `--hide=<name>`), if any.
fn probe_filter() -> Option<IShellItemFilter> {
    if let Some(hide) = std::env::args().skip(1).find_map(|a| a.strip_prefix("--hide=").map(str::to_string)) {
        return Some(HideName(hide).into());
    }
    std::env::args().any(|a| a == "--hide-all").then(|| HideAll.into())
}

/// `--pre-add`: what Windows' dialog does with a setter before its control (or item) exists.
/// Prints each call's HRESULT and the getters after the control is added, then exits without
/// showing a dialog. The wrapper's same sequence is asserted in `tests/semantics.rs`.
fn probe_pre_add(dialog: &IFileDialog, custom: &IFileDialogCustomize) {
    let before = unsafe { dialog.GetFolder() }
        .ok()
        .and_then(|i| unsafe { i.GetDisplayName(SIGDN_FILESYSPATH) }.ok())
        .map(|p| name(PCWSTR(p.0 as *const u16)))
        .unwrap_or_default();
    println!("before: folder {before:?}");
    unsafe {
        println!("before: label {:?}", custom.SetControlLabel(200, w!("label before")));
        println!("before: state {:?}", custom.SetControlState(200, CDCONTROLSTATEF(2)));
        println!("before: prominent {:?}", custom.MakeProminent(200));
        println!("before: check {:?}", custom.SetCheckButtonState(201, true));
        println!("before: edit {:?}", custom.SetEditBoxText(202, w!("before")));
        println!("before: add item {:?}", custom.AddControlItem(203, 1, w!("item before")));
        println!("before: item state {:?}", custom.SetControlItemState(203, 2, CDCONTROLSTATEF(1)));
        println!("before: selected {:?}", custom.SetSelectedControlItem(203, 2));
        println!("before: remove item {:?}", custom.RemoveControlItem(203, 9));
        println!("before: remove all {:?}", custom.RemoveAllControlItems(203));

        println!("add push {:?}", custom.AddPushButton(200, w!("button after")));
        println!("added push state {:?}", custom.GetControlState(200));
        println!("add push again {:?}", custom.AddPushButton(200, w!("button again")));
        println!("add check {:?}", custom.AddCheckButton(201, w!("check after"), false));
        println!("added check {:?}", custom.GetCheckButtonState(201));
        println!("add edit {:?}", custom.AddEditBox(202, w!("edit after")));
        let edit = custom.GetEditBoxText(202).map(|p| name(PCWSTR(p))).unwrap_or_default();
        println!("added edit text {edit:?}");
        println!("add combo {:?}", custom.AddComboBox(203));
        println!("added item state {:?}", custom.GetControlItemState(203, 2));
        println!("added selected {:?}", custom.GetSelectedControlItem(203));
        println!("add item one {:?}", custom.AddControlItem(203, 1, w!("one")));
        println!("add item two {:?}", custom.AddControlItem(203, 2, w!("two")));
        println!("after items item state {:?}", custom.GetControlItemState(203, 2));
        println!("after items selected {:?}", custom.GetSelectedControlItem(203));
        println!("add item one again {:?}", custom.AddControlItem(203, 1, w!("one again")));
        println!("add combo again {:?}", custom.AddComboBox(203));
        println!("change item state {:?}", custom.SetControlItemState(203, 1, CDCONTROLSTATEF(0)));
        println!("read item state {:?}", custom.GetControlItemState(203, 1));
        println!("select item 1 {:?}", custom.SetSelectedControlItem(203, 1));
        println!("read selected {:?}", custom.GetSelectedControlItem(203));
    }
}

fn main() -> Result<()> {
    // A per-monitor DPI aware process, as a modern app is: Windows' dialog and the wrapper's
    // picker are drawn at the real scale. (Without this, a 150 % desktop stretches the whole
    // dialog from 96 DPI and everything on it is blurry.) `--dpi-unaware` asks to be an old
    // app instead: Windows' own dialog is then the stretched one, while the picker, a process of
    // its own, is still drawn at the real scale.
    let unaware = std::env::args().any(|a| a == "--dpi-unaware");
    unsafe {
        let awareness =
            if unaware { DPI_AWARENESS_CONTEXT_UNAWARE } else { DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 };
        let _ = SetProcessDpiAwarenessContext(awareness);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    // `--native`: Windows' own dialog (the layout reference). Otherwise this build of the DLL
    // serves FileOpenDialog in this process only (DllGetClassObject, no registry): other apps
    // keep whatever dialog they have. The DLL starts the picker named by `rustyfiles-exe.txt`
    // beside this exe; it is the build beside the examples folder.
    let native = std::env::args().any(|a| a == "--native");
    // (`--registered`: the dialog class from the user's registry, as an app gets it)
    let registered = std::env::args().any(|a| a == "--registered");
    // (`--save`: the Save dialog class, for the overwrite flow)
    let save = std::env::args().any(|a| a == "--save");
    let dialog: IFileDialog = if native {
        let dialog = native_dialog(save)?;
        println!("dialog: Windows' own");
        dialog
    } else if registered {
        let clsid = if save { FileSaveDialog } else { FileOpenDialog };
        let dialog: IFileDialog = unsafe { CoCreateInstance(&clsid, None::<&IUnknown>, CLSCTX_INPROC_SERVER)? };
        println!("dialog: registered");
        dialog
    } else {
        let exe = std::env::current_exe()?;
        let dir = exe.parent().unwrap_or(std::path::Path::new("."));
        if let Some(release) = dir.parent() {
            let picker = release.join("rustyfiles.exe");
            if picker.exists() {
                let _ = std::fs::write(dir.join("rustyfiles-exe.txt"), picker.display().to_string());
            }
        }
        let clsid = if save { FileSaveDialog } else { FileOpenDialog };
        let mut f: *mut std::ffi::c_void = std::ptr::null_mut();
        let hr = unsafe { rustyfiles_dialog::DllGetClassObject(&clsid as *const GUID, &IClassFactory::IID, &mut f) };
        assert!(hr.is_ok(), "class object: {hr:?}");
        let factory = unsafe { IClassFactory::from_raw(f) };
        let dialog: IFileDialog = unsafe { factory.CreateInstance::<Option<&IUnknown>, IFileDialog>(None)? };
        println!("dialog: rustyfiles' wrapper");
        dialog
    };
    // (`--hide-all` / `--hide=<name>`: the app's IShellItemFilter)
    if let Some(filter) = probe_filter() {
        unsafe { dialog.SetFilter(&filter)? };
    }
    let custom: IFileDialogCustomize = dialog.cast()?;
    if std::env::args().any(|a| a == "--pre-add") {
        probe_pre_add(&dialog, &custom);
        return Ok(());
    }
    let plain = std::env::args().any(|a| a == "--plain");
    // (`--labels`: the app's own words for Cancel and the name field, and option bits)
    let labels = std::env::args().any(|a| a == "--labels");
    // (`--checked`: the check box starts on, for the style's checked state)
    let checked_at_start = std::env::args().any(|a| a == "--checked");
    // (`--only=kind[,kind...]`: just these kinds, repeated where the kind has two controls)
    let only: Option<Vec<String>> = std::env::args()
        .skip(1)
        .find_map(|a| a.strip_prefix("--only=").map(|s| s.split(',').map(str::to_string).collect()));
    let want = |k: &str| only.as_ref().is_none_or(|o| o.iter().any(|x| x == k));
    // (`--no-group`: the same controls with no `StartVisualGroup`, for the placement matrix)
    let no_group = std::env::args().any(|a| a == "--no-group");
    // (`--force-group`: even a `--only=` selection is wrapped in a group, for the matrix)
    let force_group = std::env::args().any(|a| a == "--force-group");
    // (`--mnemonics`: the labels carry Alt mnemonics, as Windows' dialog reads from the app's
    // `&`; the underline itself is the label's, and the dialog's own.)
    let mnemonics = std::env::args().any(|a| a == "--mnemonics");
    unsafe {
        // (`--title=...`: a distinct title when several probes are open side by side)
        let title = std::env::args()
            .skip(1)
            .find_map(|a| a.strip_prefix("--title=").map(str::to_string));
        match title {
            Some(title) => {
                let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
                dialog.SetTitle(PCWSTR(wide.as_ptr()))?;
            }
            None => dialog.SetTitle(w!("Custom controls probe"))?,
        }
        // (`--runtime-file-types`: a type list for SetFileTypeIndex to switch while open)
        if std::env::args().any(|a| a == "--runtime-file-types") {
            let specs = [
                COMDLG_FILTERSPEC { pszName: w!("All files"), pszSpec: w!("*.*") },
                COMDLG_FILTERSPEC { pszName: w!("Text files"), pszSpec: w!("*.txt") },
            ];
            dialog.SetFileTypes(&specs)?;
        }
        if std::env::args().any(|a| a == "--history-types") {
            // (a type whose OpenSavePidlMRU key has names on this machine, for measuring the
            // native name combo; diagnostic only)
            let specs = [
                COMDLG_FILTERSPEC { pszName: w!("All files"), pszSpec: w!("*.*") },
                COMDLG_FILTERSPEC { pszName: w!("Markdown"), pszSpec: w!("*.md") },
            ];
            dialog.SetFileTypes(&specs)?;
            dialog.SetFileTypeIndex(2)?;
        }
        // (`--name=<path>`: the name field starts with this; the Save button then answers it)
        if let Some(name) = std::env::args().skip(1).find_map(|a| a.strip_prefix("--name=").map(str::to_string)) {
            let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            dialog.SetFileName(PCWSTR(wide.as_ptr()))?;
        }
        // (`--folder-device=<name>[|<name>...]`: start at a device item under This PC, walked
        // through the shell's own children; for a phone's storage, whose parsing name
        // `SHCreateItemFromParsingName` does not accept)
        if let Some(chain) = std::env::args()
            .skip(1)
            .find_map(|a| a.strip_prefix("--folder-device=").map(str::to_string))
        {
            let item = device_item(&chain)?;
            dialog.SetFolder(&item)?;
        }
        // (`--folder=<path>`: the dialog starts here; the tests put one file in such a folder)
        if let Some(dir) = std::env::args().skip(1).find_map(|a| a.strip_prefix("--folder=").map(str::to_string)) {
            let wide: Vec<u16> = dir.encode_utf16().chain(std::iter::once(0)).collect();
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None::<&windows::Win32::System::Com::IBindCtx>)?;
            dialog.SetFolder(&item)?;
        }
        // (`--add-place-top=<path>` / `--add-place-bottom=<path>`: places of the app's own in the
        // navigation pane, as FDAP_TOP / FDAP_BOTTOM say)
        for arg in std::env::args().skip(1) {
            let (place, fdap) = if let Some(p) = arg.strip_prefix("--add-place-top=") {
                (Some(p.to_string()), FDAP_TOP)
            } else if let Some(p) = arg.strip_prefix("--add-place-bottom=") {
                (Some(p.to_string()), FDAP_BOTTOM)
            } else {
                (None, FDAP_TOP)
            };
            let Some(place) = place else { continue };
            let wide: Vec<u16> = place.encode_utf16().chain(std::iter::once(0)).collect();
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None::<&windows::Win32::System::Com::IBindCtx>)?;
            dialog.AddPlace(&item, fdap)?;
        }
        // (`--nav-root=<path>`: navigation stays in this folder and below it)
        if let Some(root) = std::env::args().skip(1).find_map(|a| a.strip_prefix("--nav-root=").map(str::to_string)) {
            let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None::<&windows::Win32::System::Com::IBindCtx>)?;
            dialog.cast::<IFileDialog2>()?.SetNavigationRoot(&item)?;
        }
        // (`--nav-root-device=<chain>`: the same, for a device item whose parsing name
        // `SHCreateItemFromParsingName` does not accept, such as a phone's storage)
        if let Some(chain) = std::env::args()
            .skip(1)
            .find_map(|a| a.strip_prefix("--nav-root-device=").map(str::to_string))
        {
            let item = device_item(&chain)?;
            dialog.cast::<IFileDialog2>()?.SetNavigationRoot(&item)?;
        }
        if labels {
            dialog.SetFileNameLabel(w!("Path"))?;
            dialog.SetOptions(FOS_FILEMUSTEXIST | FOS_STRICTFILETYPES)?;
            let d2: IFileDialog2 = dialog.cast()?;
            d2.SetCancelButtonLabel(w!("Dismiss"))?;
        }
        // (`--pick-folder`: a folder is the answer; `--multi`: several files may be picked)
        if std::env::args().any(|a| a == "--pick-folder") {
            dialog.SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS)?;
        }
        if std::env::args().any(|a| a == "--multi") {
            dialog.SetOptions(dialog.GetOptions()? | FOS_ALLOWMULTISELECT)?;
        }
        // (`--create-prompt`: the Save dialog asks about a name that does not exist yet)
        if std::env::args().any(|a| a == "--create-prompt") {
            dialog.SetOptions(dialog.GetOptions()? | FOS_CREATEPROMPT)?;
        }
        // (`--share-aware`: a file held open elsewhere is returned without the question)
        if std::env::args().any(|a| a == "--share-aware") {
            dialog.SetOptions(dialog.GetOptions()? | FOS_SHAREAWARE)?;
        }
        // (`--no-overwrite-prompt`: answer an existing name without the replace question)
        if std::env::args().any(|a| a == "--no-overwrite-prompt") {
            dialog.SetOptions(dialog.GetOptions()? & !FOS_OVERWRITEPROMPT)?;
        }
        // (`--no-validate`: the app takes the name as typed, invalid characters and all)
        if std::env::args().any(|a| a == "--no-validate") {
            dialog.SetOptions(dialog.GetOptions()? | FOS_NOVALIDATE)?;
        }
        // (`--no-test-create`: the app skips the dialog's test that the file can be created)
        if std::env::args().any(|a| a == "--no-test-create") {
            dialog.SetOptions(dialog.GetOptions()? | FOS_NOTESTFILECREATE)?;
        }
        // (`--no-deref-links`: an Open dialog answers the `.lnk` itself)
        if std::env::args().any(|a| a == "--no-deref-links") {
            dialog.SetOptions(dialog.GetOptions()? | FOS_NODEREFERENCELINKS)?;
        }
        // (`--text-type`: one file type, so `--strict-types` has something to enforce)
        if std::env::args().any(|a| a == "--text-type") {
            let spec = COMDLG_FILTERSPEC { pszName: w!("Text files"), pszSpec: w!("*.txt") };
            dialog.SetFileTypes(&[spec])?;
        }
        // (`--type-ext=<ext>`: one file type with this extension, for the name history's key)
        if let Some(ext) = std::env::args().skip(1).find_map(|a| a.strip_prefix("--type-ext=").map(str::to_string)) {
            let name: Vec<u16> = format!("{ext} files").encode_utf16().chain(std::iter::once(0)).collect();
            let spec: Vec<u16> = format!("*.{ext}").encode_utf16().chain(std::iter::once(0)).collect();
            let spec = COMDLG_FILTERSPEC { pszName: PCWSTR(name.as_ptr()), pszSpec: PCWSTR(spec.as_ptr()) };
            dialog.SetFileTypes(&[spec])?;
        }
        // (`--strict-types` / `--no-readonly-return`: the bits the picker checks on an Open answer)
        if std::env::args().any(|a| a == "--strict-types") {
            dialog.SetOptions(dialog.GetOptions()? | FOS_STRICTFILETYPES)?;
        }
        // (`--force-filesystem`: only file-system items may be returned; a phone's shell item is not)
        if std::env::args().any(|a| a == "--force-filesystem") {
            dialog.SetOptions(dialog.GetOptions()? | FOS_FORCEFILESYSTEM)?;
        }
        if std::env::args().any(|a| a == "--no-readonly-return") {
            dialog.SetOptions(dialog.GetOptions()? | FOS_NOREADONLYRETURN)?;
        }
        // (`--force-show-hidden`: hidden files show, whatever the picker's own setting says)
        if std::env::args().any(|a| a == "--force-show-hidden") {
            dialog.SetOptions(dialog.GetOptions()? | FOS_FORCESHOWHIDDEN)?;
        }
        // (`--force-preview`: the preview pane starts open)
        if std::env::args().any(|a| a == "--force-preview") {
            dialog.SetOptions(dialog.GetOptions()? | FOS_FORCEPREVIEWPANEON)?;
        }
        // (`--hide-pinned`: the dialog's sidebar leaves the pinned folders out)
        if std::env::args().any(|a| a == "--hide-pinned") {
            dialog.SetOptions(dialog.GetOptions()? | FOS_HIDEPINNEDPLACES)?;
        }
        // (`--collect-title`: the Save dialog collects System.Title, as "Print to PDF" does;
        // `--no-append-default` leaves the file type's own properties out)
        if save && std::env::args().any(|a| a == "--collect-title") {
            let mut raw: *mut c_void = std::ptr::null_mut();
            PSGetPropertyDescriptionListFromString(w!("prop:System.Title"), &IPropertyDescriptionList::IID, &mut raw)?;
            let list = IPropertyDescriptionList::from_raw(raw);
            let append = !std::env::args().any(|a| a == "--no-append-default");
            dialog.cast::<IFileSaveDialog>()?.SetCollectedProperties(&list, append)?;
            println!("collect: System.Title, append_default={append}");
        }
        // (`--collect-rating`: a collected property that is not a string, `System.Rating` as
        // `VT_UI4`; `--set-rating=N` gives it an initial value)
        if save && std::env::args().any(|a| a == "--collect-rating") {
            let mut raw: *mut c_void = std::ptr::null_mut();
            PSGetPropertyDescriptionListFromString(w!("prop:System.Rating"), &IPropertyDescriptionList::IID, &mut raw)?;
            let list = IPropertyDescriptionList::from_raw(raw);
            dialog.cast::<IFileSaveDialog>()?.SetCollectedProperties(&list, false)?;
            println!("collect: System.Rating");
        }
        if save
            && let Some(rating) = std::env::args().skip(1).find_map(|a| a.strip_prefix("--set-rating=").and_then(|n| n.parse::<u32>().ok()))
        {
            let store = rating_store(rating)?;
            dialog.cast::<IFileSaveDialog>()?.SetProperties(&store)?;
            println!("set rating: {rating}");
        }
        // (`--set-title=<text>`: the app's own property store, as `SetProperties` gives it)
        if let Some(title) = std::env::args().skip(1).find_map(|a| a.strip_prefix("--set-title=").map(str::to_string)) {
            let store = title_store(&title)?;
            dialog.cast::<IFileSaveDialog>()?.SetProperties(&store)?;
            println!("set title: {title:?}");
        }
        if !plain {
            // (`--nested-groups`: `StartVisualGroup` inside another, for the layout reference)
            if std::env::args().any(|a| a == "--nested-groups") {
                custom.AddText(1, w!("Nested groups"))?;
                custom.StartVisualGroup(2, w!("Outer group"))?;
                custom.AddPushButton(10, w!("Button"))?;
                // Windows' own dialog refuses a group inside a group (E_UNEXPECTED), as it
                // refuses `EnableOpenDropDown` for a menu; the wrapper passes that on.
                custom.StartVisualGroup(19, w!("Inner group")).inspect_err(|e| println!("nested group: {e:?}"))?;
                custom.AddCheckButton(11, w!("Check"), checked_at_start)?;
                custom.EndVisualGroup()?;
                custom.AddComboBox(12)?;
                custom.AddControlItem(12, 1, w!("Combo one"))?;
                custom.AddControlItem(12, 2, w!("Combo two"))?;
                custom.SetSelectedControlItem(12, 1)?;
                custom.EndVisualGroup()?;
            } else {
                if want("text") {
                    custom.AddText(1, w!("Every kind of control the dialog API offers"))?;
                    custom.AddText(18, w!("and a text line"))?;
                }
                if force_group || (!no_group && want("group")) {
                    custom.StartVisualGroup(2, w!("A group"))?;
                }
                if want("push") {
                    custom.AddPushButton(10, if mnemonics { w!("&Press me") } else { w!("Button") })?;
                }
                if want("check") {
                    custom.AddCheckButton(11, if mnemonics { w!("&Toggle me") } else { w!("Check") }, checked_at_start)?;
                }
                if want("combo") {
                    custom.AddComboBox(12)?;
                    custom.AddControlItem(12, 1, w!("Combo one"))?;
                    custom.AddControlItem(12, 2, w!("Combo two"))?;
                    custom.SetSelectedControlItem(12, 1)?;
                }
                if want("radio") {
                    custom.AddRadioButtonList(13)?;
                    custom.AddControlItem(13, 1, w!("Radio one"))?;
                    custom.AddControlItem(13, 2, w!("Radio two"))?;
                    custom.SetSelectedControlItem(13, 2)?;
                }
                if want("edit") {
                    custom.AddEditBox(14, w!("initial text"))?;
                }
                if want("menu") {
                    custom.AddMenu(15, w!("A menu"))?;
                    custom.AddControlItem(15, 1, w!("Menu item A"))?;
                    custom.AddControlItem(15, 2, w!("Menu item B"))?;
                }
                if want("drop") {
                    // Windows 11 26H2 answers E_UNEXPECTED when this is called for a menu
                    // (`AddMenu` then `EnableOpenDropDown`); without a menu it creates the command
                    // area's drop-down button. Kept as the latter, the form that works natively.
                    custom.EnableOpenDropDown(16)?;
                    custom.AddControlItem(16, 1, w!("Drop A"))?;
                    custom.AddControlItem(16, 2, w!("Drop B"))?;
                }
                if want("sep") {
                    custom.AddSeparator(17)?;
                }
                if force_group || (!no_group && want("group")) {
                    custom.EndVisualGroup()?;
                }
            }
            if std::env::args().any(|a| a == "--prominent") {
                // The Mathematica case: the app's own button in the command area.
                custom.MakeProminent(10)?;
            }
            // (`--prominent-id=<id>`: MakeProminent for another control kind, for the layout matrix)
            if let Some(id) = std::env::args().skip(1).find_map(|a| a.strip_prefix("--prominent-id=").and_then(|n| n.parse::<u32>().ok())) {
                // For the layout reference: an error here is part of what is being measured.
                let _ = custom.MakeProminent(id).inspect_err(|e| println!("prominent {id}: {e:?}"));
            }
        }
    }
    let deny_nav = std::env::args().any(|a| a == "--deny-nav");
    let deny_after = std::env::args().skip(1).find_map(|a| a.strip_prefix("--deny-nav-after=").and_then(|n| n.parse().ok()));
    let add_edit = std::env::args().any(|a| a == "--add-edit");
    let filter_on_button = std::env::args().any(|a| a == "--filter-on-button");
    let refuse_ok = std::env::args().any(|a| a == "--refuse-ok");
    let change_dialog = std::env::args().any(|a| a == "--change-dialog");
    let close_on_button = std::env::args().any(|a| a == "--close-on-button");
    let runtime_setters = std::env::args().any(|a| a == "--runtime-setters");
    let runtime_on_open = std::env::args().any(|a| a == "--runtime-on-open");
    let probe_window = std::env::args().any(|a| a == "--probe-window");
    let probe_folder = std::env::args().any(|a| a == "--probe-folder");
    let sink: IFileDialogEvents = Sink {
        deny_nav,
        deny_after,
        nav_count: std::sync::atomic::AtomicUsize::new(0),
        add_edit,
        filter_on_button,
        refuse_ok,
        change_dialog,
        close_on_button,
        runtime_setters,
        runtime_on_open,
        probe_window,
        probe_folder,
    }
    .into();
    let cookie = unsafe { dialog.Advise(&sink)? };
    let result = unsafe { dialog.Show(None) };
    let shown = result.is_ok();
    match &result {
        Ok(()) => println!("Show -> Ok"),
        Err(e) => println!("Show -> {e:?}"),
    }
    unsafe {
        let _ = dialog.Unadvise(cookie);
    }
    let checked = unsafe { custom.GetCheckButtonState(11) }.map(|b| b.as_bool()).unwrap_or(false);
    let combo = unsafe { custom.GetSelectedControlItem(12) }.unwrap_or(0);
    let radio = unsafe { custom.GetSelectedControlItem(13) }.unwrap_or(0);
    let edit = unsafe { custom.GetEditBoxText(14) }.map(|p| name(PCWSTR(p as *const u16))).unwrap_or_default();
    let name_box = unsafe { dialog.GetFileName() }.map(|p| name(PCWSTR(p.0 as *const u16))).unwrap_or_default();
    let drop = unsafe { custom.GetSelectedControlItem(16) }.unwrap_or(0);
    println!(
        "after: check={checked} combo={combo} radio={radio} edit={edit:?} name={name_box:?} drop={drop}"
    );
    // (`--log-folder`: where the dialog ended up after the answer; the native name combo moves
    // the view when a history entry from another folder is chosen, and this says whether it did)
    if std::env::args().any(|a| a == "--log-folder") {
        let folder = unsafe { dialog.GetFolder() }
            .ok()
            .and_then(|i| unsafe { i.GetDisplayName(SIGDN_FILESYSPATH) }.ok())
            .map(|p| name(PCWSTR(p.0 as *const u16)))
            .unwrap_or_default();
        println!("folder: {folder}");
    }
    // (`GetResult` after Ok: the folder a `--pick-folder` dialog answered with, say)
    let result = unsafe { dialog.GetResult() }
        .ok()
        .and_then(|i| unsafe { i.GetDisplayName(SIGDN_FILESYSPATH) }.ok())
        .map(|p| name(PCWSTR(p.0 as *const u16)))
        .unwrap_or_default();
    println!("result: {result}");
    // (`--result-item`: the answer as a shell item, for an item without a file-system path)
    if std::env::args().any(|a| a == "--result-item")
        && let Ok(item) = unsafe { dialog.GetResult() }
    {
        let display = unsafe { item.GetDisplayName(SIGDN_NORMALDISPLAY) }
            .map(|p| name(PCWSTR(p.0 as *const u16)))
            .unwrap_or_default();
        let parsing = unsafe { item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) }
            .map(|p| name(PCWSTR(p.0 as *const u16)))
            .unwrap_or_default();
        println!("result item: display={display:?} parsing={parsing:?}");
    }
    // (`--multi`: every picked path, not only the first GetResult)
    if std::env::args().any(|a| a == "--multi")
        && let Ok(open) = dialog.cast::<IFileOpenDialog>()
    {
        match unsafe { open.GetResults() } {
            Ok(items) => {
                let count = unsafe { items.GetCount() }.unwrap_or(0);
                let mut paths = Vec::new();
                for i in 0..count {
                    if let Ok(item) = unsafe { items.GetItemAt(i) }
                        && let Ok(p) = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }
                    {
                        paths.push(name(PCWSTR(p.0 as *const u16)));
                    }
                }
                println!("results: {count} [{}]", paths.join(" | "));
            }
            Err(e) => println!("results failed: {e:?}"),
        }
    }
    // (`--collect-title`: what the Save dialog hands back as the collected properties after the
    // answer; Windows' own dialog fills them from its property pane and the type's defaults.)
    if save && shown && std::env::args().any(|a| a == "--collect-title") {
        let save_dialog: IFileSaveDialog = dialog.cast()?;
        match unsafe { save_dialog.GetProperties() } {
            Ok(store) => {
                let count = unsafe { store.GetCount() }.unwrap_or(0);
                match unsafe { store.GetValue(&PKEY_Title) } {
                    Ok(mut pv) => {
                        let mut buf = [0u16; 512];
                        let read = unsafe { PropVariantToString(&pv, &mut buf) };
                        unsafe { PropVariantClear(&mut pv) }?;
                        let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
                        println!("collected: {count}, title={:?}", read.map(|()| String::from_utf16_lossy(&buf[..len])));
                    }
                    Err(e) => println!("collected: {count}, title read failed {e:?}"),
                }
            }
            Err(e) => println!("collected: GetProperties failed {e:?}"),
        }
    }
    // (`--collect-rating`: a collected number that is not a string, read back from GetProperties)
    if save && shown && std::env::args().any(|a| a == "--collect-rating") {
        let save_dialog: IFileSaveDialog = dialog.cast()?;
        match unsafe { save_dialog.GetProperties() } {
            Ok(store) => {
                let count = unsafe { store.GetCount() }.unwrap_or(0);
                let mut key = PROPERTYKEY::default();
                let key_ok = unsafe { PSGetPropertyKeyFromName(w!("System.Rating"), &mut key) }.is_ok();
                match key_ok.then(|| unsafe { store.GetValue(&key) }).transpose() {
                    Ok(Some(mut pv)) => {
                        let mut buf = [0u16; 64];
                        let read = unsafe { PropVariantToString(&pv, &mut buf) };
                        unsafe { let _ = PropVariantClear(&mut pv); }
                        let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
                        println!("collected rating: {count}, rating={:?}", read.map(|()| String::from_utf16_lossy(&buf[..len])));
                    }
                    _ => println!("collected rating: {count}, rating read failed"),
                }
            }
            Err(e) => println!("collected rating: GetProperties failed {e:?}"),
        }
    }
    // (`--apply-props`: what an app does after a Save dialog answers: it hands the picked item
    // and a property store to `IFileSaveDialog::ApplyProperties`. Read back what lands on the
    // file, so the wrapper's path is checked, not assumed.)
    if shown && save && !result.is_empty() && std::env::args().any(|a| a == "--apply-props") {
        // (an app's own save code writes the file before it applies the properties)
        if !std::path::Path::new(&result).exists() {
            let _ = std::fs::File::create(&result);
        }
        let title = "rustyfiles apply test";
        let applied = (|| -> Result<()> {
            let store = unsafe { title_store(title)? };
            let wide: Vec<u16> = result.encode_utf16().chain(std::iter::once(0)).collect();
            let item: IShellItem =
                unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>)? };
            let save_dialog: IFileSaveDialog = dialog.cast()?;
            unsafe {
                save_dialog.ApplyProperties(&item, &store, HWND(std::ptr::null_mut()), None::<&IFileOperationProgressSink>)?;
            }
            Ok(())
        })();
        match &applied {
            Ok(()) => println!("apply: Ok"),
            Err(e) => println!("apply: {e:?}"),
        }
        match unsafe { stored_title(&result) } {
            Ok(t) => println!("applied title: {t:?}"),
            Err(e) => println!("applied title read failed: {e:?}"),
        }
    }
    Ok(())
}

/// A memory property store with `System.Rating` (`VT_UI4`), as an app's save code builds before
/// `SetProperties`.
unsafe fn rating_store(value: u32) -> Result<IPropertyStore> {
    let mut raw: *mut c_void = std::ptr::null_mut();
    unsafe { PSCreateMemoryPropertyStore(&IPropertyStore::IID, &mut raw)? };
    let store = unsafe { IPropertyStore::from_raw(raw) };
    let mut key = PROPERTYKEY::default();
    unsafe { PSGetPropertyKeyFromName(w!("System.Rating"), &mut key)? };
    use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
    let mut pv = PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_UI4,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 { ulVal: value },
            }),
        },
    };
    let set = unsafe { store.SetValue(&key, &pv) };
    unsafe { PropVariantClear(&mut pv) }?;
    set?;
    unsafe { store.Commit()? };
    Ok(store)
}

/// A memory property store with one string property, as an app's save code builds before
/// `ApplyProperties`.
unsafe fn title_store(title: &str) -> Result<IPropertyStore> {
    let mut raw: *mut c_void = std::ptr::null_mut();
    unsafe { PSCreateMemoryPropertyStore(&IPropertyStore::IID, &mut raw)? };
    let store = unsafe { IPropertyStore::from_raw(raw) };
    let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let mem = unsafe { CoTaskMemAlloc(wide.len() * 2) } as *mut u16;
    if mem.is_null() {
        return Err(E_FAIL.into());
    }
    unsafe { std::ptr::copy_nonoverlapping(wide.as_ptr(), mem, wide.len()) };
    use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
    let mut pv = PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_LPWSTR,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 { pwszVal: windows::core::PWSTR(mem) },
            }),
        },
    };
    let set = unsafe { store.SetValue(&PKEY_Title, &pv) };
    unsafe { PropVariantClear(&mut pv) }?;
    set?;
    unsafe { store.Commit()? };
    Ok(store)
}

/// The title the property system reads back from a file.
unsafe fn stored_title(path: &str) -> Result<String> {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let store: IPropertyStore =
        unsafe { SHGetPropertyStoreFromParsingName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>, GPS_DEFAULT)? };
    let mut pv = unsafe { store.GetValue(&PKEY_Title)? };
    let mut buf = [0u16; 512];
    let read = unsafe { PropVariantToString(&pv, &mut buf) };
    unsafe { PropVariantClear(&mut pv) }?;
    read?;
    let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    Ok(String::from_utf16_lossy(&buf[..len]))
}
