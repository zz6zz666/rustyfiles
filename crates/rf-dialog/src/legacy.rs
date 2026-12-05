//! Windows' old dialog APIs — `GetOpenFileName`, `GetSaveFileName`, `SHBrowseForFolder` — in the
//! programs that never ask COM for a dialog and so never load this DLL.
//!
//! The replacement is a hook of the program's own import table: every loaded module that imports
//! one of those functions gets its entry pointed at the function below. comdlg32.dll itself is
//! not patched, so the original function is still reachable for the cases the picker cannot
//! carry (a dialog hook or a custom template, a shell process, a DLP hook): those calls go to
//! Windows' dialog as before.
//!
//! Getting in: `rustyfiles-dialog-hook.exe` installs a `WH_GETMESSAGE` hook whose procedure is
//! [`RustyfilesLegacyHookProc`], so Windows maps this DLL into each program that pumps messages.
//! The first message a program pumps patches it, and the module pins itself: the replaced
//! imports must stay valid after the hook is removed. The 32-bit programs need the 32-bit
//! injector and DLL; a 64-bit hook cannot be injected into them.

use std::ffi::c_void;
use std::panic::AssertUnwindSafe;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows::core::{BOOL, PCSTR, PCWSTR, PWSTR, s, w};
use windows::Win32::Foundation::{HMODULE, LPARAM, LRESULT, S_OK, WPARAM};
use windows::Win32::Globalization::{CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar, WideCharToMultiByte};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED, IBindCtx, IClassFactory};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW, GetProcAddress, LoadLibraryW,
};
use windows::Win32::System::Memory::{PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualProtect};
use windows::Win32::System::ProcessStatus::EnumProcessModules;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::Controls::Dialogs::{
    OFN_ALLOWMULTISELECT, OFN_CREATEPROMPT, OFN_DONTADDTORECENT, OFN_ENABLEHOOK, OFN_ENABLETEMPLATE, OFN_ENABLETEMPLATEHANDLE,
    OFN_FILEMUSTEXIST, OFN_FORCESHOWHIDDEN, OFN_NODEREFERENCELINKS, OFN_NOREADONLYRETURN, OFN_NOTESTFILECREATE, OFN_NOVALIDATE,
    OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OFN_SHAREAWARE, OPENFILENAMEA, OPENFILENAMEW,
};
use windows::Win32::UI::Shell::{
    BROWSEINFOW, FILEOPENDIALOGOPTIONS, FOS_ALLOWMULTISELECT, FOS_CREATEPROMPT, FOS_DONTADDTORECENT,
    FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_FORCESHOWHIDDEN, FOS_NODEREFERENCELINKS, FOS_NOREADONLYRETURN, FOS_NOTESTFILECREATE,
    FOS_NOVALIDATE, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FOS_SHAREAWARE, FileOpenDialog, FileSaveDialog,
    IFileDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName, SHGetPathFromIDListW, SHParseDisplayName,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::Shell::Common::{COMDLG_FILTERSPEC, ITEMIDLIST};
use windows::Win32::UI::WindowsAndMessaging::CallNextHookEx;
use windows::core::Interface;

/// A `WH_GETMESSAGE` hook: the system calls it in each program that pumps a message. The first
/// call patches that program's imports; the rest only rescan for modules loaded later.
///
/// # Safety
/// Installed with `SetWindowsHookExW`; the arguments are the system's.
#[unsafe(no_mangle)]
pub extern "system" fn RustyfilesLegacyHookProc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        ensure_installed();
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

static INSTALLED: AtomicBool = AtomicBool::new(false);
static LAST_SCAN: AtomicU64 = AtomicU64::new(0);
static CUSTOM_FALLBACK_LOGGED: AtomicBool = AtomicBool::new(false);

/// Records once per program what made a legacy call go to Windows' dialog instead of the picker:
/// the executable, the flags and whether a custom template came with them. That is the one part
/// of the old API the out-of-process picker cannot carry, and this is how its real-world size is
/// measured (dialog.log) rather than guessed.
fn log_fallback(flags: u32, template: bool) {
    if !CUSTOM_FALLBACK_LOGGED.swap(true, Ordering::Relaxed) {
        crate::log(&format!(
            "legacy: {} uses an old dialog customization (flags 0x{flags:x}, template: {}); Windows' dialog shown",
            crate::com::exe_name(),
            if template { "yes" } else { "no" }
        ));
    }
}

fn ensure_installed() {
    if INSTALLED.load(Ordering::Acquire) {
        // a module loaded after the first scan (a plugin that brings its own dialog) is patched
        // before the message that may open its dialog, at most every two seconds
        let now = unsafe { GetTickCount64() };
        let last = LAST_SCAN.load(Ordering::Relaxed);
        if now.saturating_sub(last) >= 2_000 {
            LAST_SCAN.store(now, Ordering::Relaxed);
            unsafe { patch_modules() };
        }
        return;
    }
    if !wanted() {
        return;
    }
    unsafe {
        patch_modules();
        pin_self();
    }
    INSTALLED.store(true, Ordering::Release);
    crate::log(&format!("legacy: hooked the old dialog APIs in {}", crate::com::exe_name()));
}

/// Whether this program may be patched at all: never the shell (issue 977), never a program a
/// DLP hook watches, never rustyfiles itself, and never when the user asked for Windows' dialog.
fn wanted() -> bool {
    if std::env::var_os("RUSTYFILES_DIALOG_OFF").is_some() || std::env::var_os("RUSTYFILES_WINDOWS_DIALOG").is_some() {
        return false;
    }
    let exe = crate::com::exe_name().to_ascii_lowercase();
    if matches!(exe.as_str(), "rustyfiles.exe" | "directlook.exe" | "rustyfiles-dialog-hook.exe") {
        return false;
    }
    !crate::com::is_shell(&exe) && crate::com::hooked_by().is_none()
}

/// RF_DIALOG_TRACE=1: the steps of a legacy call, to dialog.log (diagnosing an app).
fn trace(line: &str) {
    if std::env::var_os("RF_DIALOG_TRACE").is_some() {
        crate::log(line);
    }
}

/// Keeps this DLL mapped once its imports are in use: removing the hook unloads a DLL the system
/// loaded for it, and the patched entries would then point at freed code.
fn pin_self() {
    let mut module = HMODULE::default();
    let address = RustyfilesLegacyHookProc as *const () as *const u16;
    unsafe {
        let _ = GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN, PCWSTR(address), &mut module);
    }
}

unsafe fn patch_modules() {
    let mut needed = 0u32;
    let mut modules = vec![HMODULE::default(); 1024];
    let bytes = (modules.len() * std::mem::size_of::<HMODULE>()) as u32;
    if unsafe { EnumProcessModules(GetCurrentProcess(), modules.as_mut_ptr(), bytes, &mut needed) }.is_err() {
        return;
    }
    let count = (needed as usize / std::mem::size_of::<HMODULE>()).min(modules.len());
    for module in &modules[..count] {
        if !module.0.is_null() {
            unsafe { hook_module(module.0 as *mut u8) };
        }
    }
}

// -------------------------------------------------------------------------------------------------
// PE import tables

const IMAGE_DOS_SIGNATURE: u16 = 0x5A4D;
const IMAGE_NT_SIGNATURE: u32 = 0x0000_4550;
const IMPORT_DIRECTORY: usize = 1;
const DELAY_IMPORT_DIRECTORY: usize = 13;

#[repr(C)]
struct ImportDescriptor {
    original_first_thunk: u32,
    time_date_stamp: u32,
    forwarder_chain: u32,
    name: u32,
    first_thunk: u32,
}

#[repr(C)]
struct DelayImportDescriptor {
    attributes: u32,
    dll_name: u32,
    module_handle: u32,
    import_address_table: u32,
    import_name_table: u32,
    bound_import_address_table: u32,
    unload_information_table: u32,
    time_date_stamp: u32,
}

unsafe fn read_u16(p: *const u8) -> u16 {
    unsafe { (p as *const u16).read_unaligned() }
}

unsafe fn read_u32(p: *const u8) -> u32 {
    unsafe { (p as *const u32).read_unaligned() }
}

unsafe fn read_usize(p: *const u8, wide: bool) -> usize {
    if wide { unsafe { (p as *const u64).read_unaligned() as usize } } else { unsafe { read_u32(p) as usize } }
}

/// Whether the image is PE32+ and where its data directories are.
unsafe fn image_dirs(base: *mut u8) -> Option<(bool, *const u8, usize)> {
    if unsafe { read_u16(base) } != IMAGE_DOS_SIGNATURE {
        return None;
    }
    let nt = unsafe { base.add(read_u32(base.add(0x3C)) as usize) };
    if unsafe { read_u32(nt) } != IMAGE_NT_SIGNATURE {
        return None;
    }
    let optional = unsafe { nt.add(24) };
    let (wide, count_offset, dirs_offset) = match unsafe { read_u16(optional) } {
        0x20B => (true, 108, 112),
        0x10B => (false, 92, 96),
        _ => return None,
    };
    let count = unsafe { read_u32(optional.add(count_offset)) } as usize;
    Some((wide, unsafe { optional.add(dirs_offset) }, count))
}

unsafe fn directory_rva(dirs: *const u8, count: usize, index: usize) -> Option<u32> {
    if index >= count {
        return None;
    }
    let rva = unsafe { read_u32(dirs.add(index * 8)) };
    (rva != 0).then_some(rva)
}

unsafe fn c_string(base: *const u8, rva: u32) -> String {
    let p = unsafe { base.add(rva as usize) };
    let mut len = 0usize;
    // an import name is short; the bound keeps a malformed image from walking memory
    while len < 256 && unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(p, len) }).into_owned()
}

unsafe fn hook_module(base: *mut u8) {
    let Some((wide, dirs, count)) = (unsafe { image_dirs(base) }) else { return };
    if let Some(rva) = unsafe { directory_rva(dirs, count, IMPORT_DIRECTORY) } {
        unsafe { walk_imports(base, rva, wide) };
    }
    if let Some(rva) = unsafe { directory_rva(dirs, count, DELAY_IMPORT_DIRECTORY) } {
        unsafe { walk_delay_imports(base, rva, wide) };
    }
}

unsafe fn walk_imports(base: *mut u8, rva: u32, wide: bool) {
    let mut at = unsafe { base.add(rva as usize) };
    loop {
        let descriptor = unsafe { &*(at as *const ImportDescriptor) };
        if descriptor.name == 0 {
            break;
        }
        // without the name table the entries are already addresses (a bound image), nothing to match
        if descriptor.original_first_thunk != 0 {
            let dll = unsafe { c_string(base, descriptor.name) };
            unsafe { patch_thunks(base, descriptor.original_first_thunk, descriptor.first_thunk, wide, &dll) };
        }
        at = unsafe { at.add(std::mem::size_of::<ImportDescriptor>()) };
    }
}

unsafe fn walk_delay_imports(base: *mut u8, rva: u32, wide: bool) {
    let mut at = unsafe { base.add(rva as usize) };
    loop {
        let descriptor = unsafe { &*(at as *const DelayImportDescriptor) };
        if descriptor.dll_name == 0 {
            break;
        }
        // the fields are RVAs when bit 0 of Attributes is set, VAs otherwise
        let rva_of = |value: u32| {
            if descriptor.attributes & 1 != 0 { value } else { (value as usize).wrapping_sub(base as usize) as u32 }
        };
        let dll = unsafe { c_string(base, rva_of(descriptor.dll_name)) };
        let int = rva_of(descriptor.import_name_table);
        let iat = rva_of(descriptor.import_address_table);
        if int != 0 && iat != 0 {
            unsafe { patch_thunks(base, int, iat, wide, &dll) };
        }
        at = unsafe { at.add(std::mem::size_of::<DelayImportDescriptor>()) };
    }
}

unsafe fn patch_thunks(base: *mut u8, names_rva: u32, iat_rva: u32, wide: bool, dll: &str) {
    let size = if wide { 8 } else { 4 };
    let ordinal_flag = if wide { 1usize << (usize::BITS - 1) } else { 1usize << 31 };
    let mut index = 0usize;
    loop {
        let names = unsafe { base.add(names_rva as usize + index * size) };
        let value = unsafe { read_usize(names, wide) };
        if value == 0 {
            break;
        }
        if value & ordinal_flag == 0 {
            // IMAGE_IMPORT_BY_NAME: a two-byte hint, then the name
            let name = unsafe { c_string(base, value as u32 + 2) };
            if let Some(replacement) = replacement(dll, &name) {
                let slot = unsafe { base.add(iat_rva as usize + index * size) } as *mut usize;
                let mut old = PAGE_PROTECTION_FLAGS(0);
                if unsafe { VirtualProtect(slot as *const c_void, size, PAGE_READWRITE, &mut old) }.is_ok() {
                    unsafe { slot.write_unaligned(replacement as usize) };
                    let mut ignored = PAGE_PROTECTION_FLAGS(0);
                    let _ = unsafe { VirtualProtect(slot as *const c_void, size, old, &mut ignored) };
                }
            }
        }
        index += 1;
        if index > 65_536 {
            break;
        }
    }
}

fn replacement(dll: &str, name: &str) -> Option<*const c_void> {
    if dll.eq_ignore_ascii_case("comdlg32.dll") {
        match name {
            "GetOpenFileNameW" => Some(get_open_w as *const () as *const c_void),
            "GetOpenFileNameA" => Some(get_open_a as *const () as *const c_void),
            "GetSaveFileNameW" => Some(get_save_w as *const () as *const c_void),
            "GetSaveFileNameA" => Some(get_save_a as *const () as *const c_void),
            _ => None,
        }
    } else if dll.eq_ignore_ascii_case("shell32.dll") && name == "SHBrowseForFolderW" {
        Some(browse_w as *const () as *const c_void)
    } else {
        None
    }
}

// -------------------------------------------------------------------------------------------------
// The dialog itself

struct ComScope(bool);
impl ComScope {
    fn init() -> ComScope {
        // S_FALSE means the thread was already initialized and this call added no count to release
        ComScope(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) } == S_OK)
    }
}
impl Drop for ComScope {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// Our dialog class from this DLL, without going through the registry: an elevated program (and
/// one that never initialized COM) still gets the picker. `DllGetClassObject` itself answers
/// Windows' class in the shell and in a DLP-watched program.
unsafe fn our_dialog(save: bool) -> Option<IFileDialog> {
    let clsid = if save { FileSaveDialog } else { FileOpenDialog };
    let mut out: *mut c_void = ptr::null_mut();
    let hr = unsafe { crate::DllGetClassObject(&clsid, &IClassFactory::IID, &mut out) };
    if hr.is_err() || out.is_null() {
        return None;
    }
    let factory = unsafe { IClassFactory::from_raw(out) };
    unsafe { factory.CreateInstance::<Option<&windows::core::IUnknown>, IFileDialog>(None) }.ok()
}

unsafe extern "system" fn get_open_w(ofn: *mut OPENFILENAMEW) -> BOOL {
    if ofn.is_null() {
        return BOOL(0);
    }
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| unsafe { run_dialog(false, &mut *ofn) }));
    trace("legacy: returned from the dialog");
    match result {
        Ok(answer) => answer,
        Err(_) => unsafe { call_original_w(false, &mut *ofn) },
    }
}

unsafe extern "system" fn get_save_w(ofn: *mut OPENFILENAMEW) -> BOOL {
    if ofn.is_null() {
        return BOOL(0);
    }
    match std::panic::catch_unwind(AssertUnwindSafe(|| unsafe { run_dialog(true, &mut *ofn) })) {
        Ok(answer) => answer,
        Err(_) => unsafe { call_original_w(true, &mut *ofn) },
    }
}

unsafe extern "system" fn get_open_a(ofn: *mut OPENFILENAMEA) -> BOOL {
    if ofn.is_null() {
        return BOOL(0);
    }
    match std::panic::catch_unwind(AssertUnwindSafe(|| unsafe { run_dialog_a(false, &mut *ofn) })) {
        Ok(answer) => answer,
        Err(_) => unsafe { call_original_a(false, &mut *ofn) },
    }
}

unsafe extern "system" fn get_save_a(ofn: *mut OPENFILENAMEA) -> BOOL {
    if ofn.is_null() {
        return BOOL(0);
    }
    match std::panic::catch_unwind(AssertUnwindSafe(|| unsafe { run_dialog_a(true, &mut *ofn) })) {
        Ok(answer) => answer,
        Err(_) => unsafe { call_original_a(true, &mut *ofn) },
    }
}

unsafe fn run_dialog(save: bool, ofn: &mut OPENFILENAMEW) -> BOOL {
    if (ofn.lStructSize as usize) < std::mem::size_of::<OPENFILENAMEW>() {
        return unsafe { call_original_w(save, ofn) };
    }
    if unsupported(ofn.Flags.0) {
        let template = ofn.lpTemplateName;
        log_fallback(ofn.Flags.0, !template.is_null());
        return unsafe { call_original_w(save, ofn) };
    }
    let _com = ComScope::init();
    let Some(dialog) = (unsafe { our_dialog(save) }) else { return unsafe { call_original_w(save, ofn) } };

    let mut options = FOS_FORCEFILESYSTEM.0;
    for (from, to) in [
        (OFN_ALLOWMULTISELECT.0, FOS_ALLOWMULTISELECT.0),
        (OFN_CREATEPROMPT.0, FOS_CREATEPROMPT.0),
        (OFN_DONTADDTORECENT.0, FOS_DONTADDTORECENT.0),
        (OFN_FILEMUSTEXIST.0, FOS_FILEMUSTEXIST.0),
        (OFN_FORCESHOWHIDDEN.0, FOS_FORCESHOWHIDDEN.0),
        (OFN_NODEREFERENCELINKS.0, FOS_NODEREFERENCELINKS.0),
        (OFN_NOREADONLYRETURN.0, FOS_NOREADONLYRETURN.0),
        (OFN_NOTESTFILECREATE.0, FOS_NOTESTFILECREATE.0),
        (OFN_NOVALIDATE.0, FOS_NOVALIDATE.0),
        (OFN_OVERWRITEPROMPT.0, FOS_OVERWRITEPROMPT.0),
        (OFN_PATHMUSTEXIST.0, FOS_PATHMUSTEXIST.0),
        (OFN_SHAREAWARE.0, FOS_SHAREAWARE.0),
    ] {
        if ofn.Flags.0 & from != 0 {
            options |= to;
        }
    }
    unsafe { dialog.SetOptions(FILEOPENDIALOGOPTIONS(options)) }.ok();

    unsafe {
        let specs = filter_specs(ofn.lpstrFilter);
        if !specs.is_empty() {
            dialog.SetFileTypes(&specs).ok();
            if ofn.nFilterIndex > 0 {
                dialog.SetFileTypeIndex(ofn.nFilterIndex).ok();
            }
        }
        let title = ofn.lpstrTitle;
        if !title.is_null() {
            dialog.SetTitle(title).ok();
        }
        let initial = pwstr_string(ofn.lpstrFile, ofn.nMaxFile as usize);
        if !initial.is_empty() {
            let wide = wide(&initial);
            dialog.SetFileName(PCWSTR(wide.as_ptr())).ok();
        }
        let dir = pcwstr_string(ofn.lpstrInitialDir);
        if !dir.is_empty() {
            let wide = wide(&dir);
            if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide.as_ptr()), None::<&IBindCtx>) {
                dialog.SetFolder(&item).ok();
            }
        }
        let ext = pcwstr_string(ofn.lpstrDefExt);
        if !ext.is_empty() {
            let wide = wide(&ext);
            dialog.SetDefaultExtension(PCWSTR(wide.as_ptr())).ok();
        }
    }

    let shown = unsafe { dialog.Show(Some(ofn.hwndOwner)) };
    trace(&format!("legacy: Show answered {}", shown.is_ok()));
    let answer = match shown {
        Ok(()) => unsafe { fill_w(ofn, &dialog) },
        Err(_) => BOOL(0),
    };
    trace("legacy: answer built");
    drop(dialog);
    trace("legacy: dialog dropped");
    drop(_com);
    trace("legacy: com released");
    answer
}

fn unsupported(flags: u32) -> bool {
    flags & (OFN_ENABLEHOOK.0 | OFN_ENABLETEMPLATE.0 | OFN_ENABLETEMPLATEHANDLE.0) != 0
}

/// The OPENFILENAME filter is description/pattern pairs, ended by an empty description.
unsafe fn filter_specs(filter: PCWSTR) -> Vec<COMDLG_FILTERSPEC> {
    let mut specs = Vec::new();
    let mut at = filter.0;
    if at.is_null() {
        return specs;
    }
    loop {
        if unsafe { *at } == 0 {
            break;
        }
        let name = at;
        while unsafe { *at } != 0 {
            at = unsafe { at.add(1) };
        }
        at = unsafe { at.add(1) };
        if unsafe { *at } == 0 {
            break;
        }
        let spec = at;
        while unsafe { *at } != 0 {
            at = unsafe { at.add(1) };
        }
        at = unsafe { at.add(1) };
        specs.push(COMDLG_FILTERSPEC { pszName: PCWSTR(name), pszSpec: PCWSTR(spec) });
        if specs.len() >= 64 {
            break;
        }
    }
    specs
}

unsafe fn fill_w(ofn: &mut OPENFILENAMEW, dialog: &IFileDialog) -> BOOL {
    let paths = unsafe { picked(dialog) };
    if paths.is_empty() {
        return BOOL(0);
    }
    let multi = ofn.Flags.0 & OFN_ALLOWMULTISELECT.0 != 0 && paths.len() > 1;
    let mut buffer: Vec<u16> = Vec::new();
    let mut name_start: usize;
    if multi {
        let first = std::path::Path::new(&paths[0]);
        let Some(dir) = first.parent() else { return BOOL(0) };
        let dir_text = dir.to_string_lossy();
        buffer.extend(dir_text.encode_utf16());
        name_start = buffer.len() + 1;
        let mut same_folder = true;
        for path in &paths {
            let path = std::path::Path::new(path);
            if path.parent() != Some(dir) {
                same_folder = false;
                break;
            }
            buffer.push(0);
            if let Some(name) = path.file_name() {
                buffer.extend(name.to_string_lossy().encode_utf16());
            }
        }
        if same_folder {
            buffer.push(0);
            buffer.push(0);
            // nFileOffset: the first name, after the folder and its null
        } else {
            buffer.clear();
            buffer.extend(paths[0].encode_utf16());
            buffer.push(0);
            name_start = path_name_start(&paths[0]);
        }
    } else {
        buffer.extend(paths[0].encode_utf16());
        buffer.push(0);
        name_start = path_name_start(&paths[0]);
    }
    let capacity = ofn.nMaxFile as usize;
    if buffer.len() > capacity {
        crate::log(&format!("legacy: the answer needs {} units, the app gave {capacity}", buffer.len()));
        return BOOL(0);
    }
    unsafe { ptr::copy_nonoverlapping(buffer.as_ptr(), ofn.lpstrFile.0, buffer.len()) };

    let file_name = std::path::Path::new(&paths[0]).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let file_title = ofn.lpstrFileTitle;
    let title_capacity = ofn.nMaxFileTitle;
    if !file_title.is_null() && title_capacity > 0 {
        unsafe { write_string(file_title, title_capacity as usize, &file_name) };
    }
    ofn.nFileOffset = name_start.min(u16::MAX as usize) as u16;
    ofn.nFileExtension = if multi { 0 } else { extension_start(&paths[0]).min(u16::MAX as usize) as u16 };
    trace(&format!("legacy: filled {} units (name at {name_start}, {} path(s))", buffer.len(), paths.len()));
    BOOL(1)
}

unsafe fn picked(dialog: &IFileDialog) -> Vec<String> {
    let mut paths = Vec::new();
    if let Ok(open) = dialog.cast::<IFileOpenDialog>() {
        if let Ok(items) = unsafe { open.GetResults() } {
            let count = unsafe { items.GetCount() }.unwrap_or(0);
            for index in 0..count {
                if let Ok(item) = unsafe { items.GetItemAt(index) } {
                    if let Some(path) = unsafe { item_path(&item) } {
                        paths.push(path);
                    }
                }
            }
        }
    }
    if paths.is_empty() {
        if let Ok(item) = unsafe { dialog.GetResult() } {
            if let Some(path) = unsafe { item_path(&item) } {
                paths.push(path);
            }
        }
    }
    paths
}

unsafe fn item_path(item: &IShellItem) -> Option<String> {
    let name = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }
        .or_else(|_| unsafe { item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) })
        .ok()?;
    let text = unsafe { name.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(name.0 as *const c_void)) };
    text
}

fn path_name_start(path: &str) -> usize {
    match path.rfind(['\\', '/']) {
        Some(index) => path[..=index].encode_utf16().count(),
        None => 0,
    }
}

fn extension_start(path: &str) -> usize {
    let separator = path.rfind(['\\', '/']).unwrap_or(0);
    match path.rfind('.').filter(|&dot| dot > separator) {
        Some(dot) => path[..dot].encode_utf16().count(),
        None => 0,
    }
}

unsafe fn call_original_w(save: bool, ofn: &mut OPENFILENAMEW) -> BOOL {
    let Ok(library) = (unsafe { LoadLibraryW(w!("comdlg32.dll")) }) else { return BOOL(0) };
    let name = if save { s!("GetSaveFileNameW") } else { s!("GetOpenFileNameW") };
    let Some(function) = (unsafe { GetProcAddress(library, name) }) else { return BOOL(0) };
    let function: unsafe extern "system" fn(*mut OPENFILENAMEW) -> BOOL = unsafe { std::mem::transmute(function) };
    unsafe { function(ofn) }
}

unsafe extern "system" fn browse_w(bi: *mut BROWSEINFOW) -> *mut ITEMIDLIST {
    if bi.is_null() {
        return ptr::null_mut();
    }
    match std::panic::catch_unwind(AssertUnwindSafe(|| unsafe { run_browse(&mut *bi) })) {
        Ok(answer) => answer,
        Err(_) => unsafe { call_original_browse(&mut *bi) },
    }
}

unsafe fn run_browse(bi: &mut BROWSEINFOW) -> *mut ITEMIDLIST {
    // a callback drives Windows' own tree; ours has no window to hand it
    if bi.lpfn.is_some() {
        return unsafe { call_original_browse(bi) };
    }
    let _com = ComScope::init();
    let Some(dialog) = (unsafe { our_dialog(false) }) else { return unsafe { call_original_browse(bi) } };
    unsafe { dialog.SetOptions(FILEOPENDIALOGOPTIONS(FOS_PICKFOLDERS.0 | FOS_FORCEFILESYSTEM.0)) }.ok();
    if !bi.lpszTitle.is_null() {
        unsafe { dialog.SetTitle(bi.lpszTitle) }.ok();
    }
    if !bi.pidlRoot.is_null() {
        let mut path = [0u16; 260];
        if unsafe { SHGetPathFromIDListW(bi.pidlRoot, &mut path) }.as_bool() {
            if let Some(end) = path.iter().position(|&c| c == 0) {
                if end > 0 {
                    let wide = wide(&String::from_utf16_lossy(&path[..end]));
                    if let Ok(item) = unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide.as_ptr()), None::<&IBindCtx>) } {
                        unsafe { dialog.SetFolder(&item) }.ok();
                    }
                }
            }
        }
    }
    match unsafe { dialog.Show(Some(bi.hwndOwner)) } {
        Ok(()) => {
            let Ok(item) = (unsafe { dialog.GetResult() }) else { return ptr::null_mut() };
            let Some(path) = (unsafe { item_path(&item) }) else { return ptr::null_mut() };
            let wide = wide(&path);
            let mut pidl: *mut ITEMIDLIST = ptr::null_mut();
            if unsafe { SHParseDisplayName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>, &mut pidl, 0, None) }.is_err() || pidl.is_null() {
                return ptr::null_mut();
            }
            if !bi.pszDisplayName.is_null() {
                unsafe { write_string(bi.pszDisplayName, 260, &path) };
            }
            pidl
        }
        Err(_) => ptr::null_mut(),
    }
}

unsafe fn call_original_browse(bi: &mut BROWSEINFOW) -> *mut ITEMIDLIST {
    let Ok(library) = (unsafe { LoadLibraryW(w!("shell32.dll")) }) else { return ptr::null_mut() };
    let Some(function) = (unsafe { GetProcAddress(library, s!("SHBrowseForFolderW")) }) else { return ptr::null_mut() };
    let function: unsafe extern "system" fn(*mut BROWSEINFOW) -> *mut ITEMIDLIST = unsafe { std::mem::transmute(function) };
    unsafe { function(bi) }
}

// -------------------------------------------------------------------------------------------------
// The ANSI entry points: the same dialog, with the strings converted around it

unsafe fn run_dialog_a(save: bool, ofn: &mut OPENFILENAMEA) -> BOOL {
    if (ofn.lStructSize as usize) < std::mem::size_of::<OPENFILENAMEA>() {
        return unsafe { call_original_a(save, ofn) };
    }
    if unsupported(ofn.Flags.0) {
        let template = ofn.lpTemplateName;
        log_fallback(ofn.Flags.0, !template.is_null());
        return unsafe { call_original_a(save, ofn) };
    }
    let capacity = (ofn.nMaxFile as usize).max(1);
    let mut file = vec![0u16; capacity];
    let initial_file = ofn.lpstrFile;
    if !initial_file.is_null() {
        let mut length = 0usize;
        while length < capacity && unsafe { *initial_file.0.add(length) } != 0 {
            length += 1;
        }
        let bytes = unsafe { std::slice::from_raw_parts(initial_file.0 as *const u8, length) };
        let wide = ansi(bytes);
        let copy = wide.len().min(file.len());
        file[..copy].copy_from_slice(&wide[..copy]);
    }
    let mut title = vec![0u16; (ofn.nMaxFileTitle as usize).max(260)];
    let filter = unsafe { ansi_double(ofn.lpstrFilter) };
    let initial = unsafe { ansi_single(ofn.lpstrInitialDir) };
    let heading = unsafe { ansi_single(ofn.lpstrTitle) };
    let extension = unsafe { ansi_single(ofn.lpstrDefExt) };

    let mut wide_ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    wide_ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    wide_ofn.hwndOwner = ofn.hwndOwner;
    wide_ofn.hInstance = ofn.hInstance;
    wide_ofn.lpstrFilter = filter.as_ref().map_or(PCWSTR(ptr::null()), |v| PCWSTR(v.as_ptr()));
    wide_ofn.nFilterIndex = ofn.nFilterIndex;
    wide_ofn.lpstrFile = PWSTR(file.as_mut_ptr());
    wide_ofn.nMaxFile = file.len() as u32;
    wide_ofn.lpstrFileTitle = PWSTR(title.as_mut_ptr());
    wide_ofn.nMaxFileTitle = title.len() as u32;
    wide_ofn.lpstrInitialDir = initial.as_ref().map_or(PCWSTR(ptr::null()), |v| PCWSTR(v.as_ptr()));
    wide_ofn.lpstrTitle = heading.as_ref().map_or(PCWSTR(ptr::null()), |v| PCWSTR(v.as_ptr()));
    wide_ofn.Flags = ofn.Flags;
    wide_ofn.lpstrDefExt = extension.as_ref().map_or(PCWSTR(ptr::null()), |v| PCWSTR(v.as_ptr()));
    wide_ofn.lCustData = ofn.lCustData;
    wide_ofn.FlagsEx = ofn.FlagsEx;

    let answer = unsafe { run_dialog(save, &mut wide_ofn) };
    if !answer.as_bool() {
        return answer;
    }
    let length = if wide_ofn.Flags.0 & OFN_ALLOWMULTISELECT.0 != 0 { double_length(&file) } else { single_length(&file) };
    let count = unsafe { WideCharToMultiByte(CP_ACP, 0, &file[..length], None, PCSTR::null(), None) };
    if count <= 0 || count as usize > ofn.nMaxFile as usize {
        return BOOL(0);
    }
    let mut bytes = vec![0u8; count as usize];
    unsafe { WideCharToMultiByte(CP_ACP, 0, &file[..length], Some(&mut bytes), PCSTR::null(), None) };
    unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), ofn.lpstrFile.0, bytes.len()) };
    let file_title = ofn.lpstrFileTitle;
    let title_capacity = ofn.nMaxFileTitle;
    if !file_title.is_null() && title_capacity > 0 {
        let name_length = single_length(&title);
        let name_count = unsafe { WideCharToMultiByte(CP_ACP, 0, &title[..name_length], None, PCSTR::null(), None) };
        if name_count > 0 && name_count as usize <= title_capacity as usize {
            let mut name_bytes = vec![0u8; name_count as usize];
            unsafe { WideCharToMultiByte(CP_ACP, 0, &title[..name_length], Some(&mut name_bytes), PCSTR::null(), None) };
            unsafe { ptr::copy_nonoverlapping(name_bytes.as_ptr(), file_title.0, name_bytes.len()) };
        }
    }
    ofn.nFileOffset = unsafe { wide_offset_to_ansi(&file, wide_ofn.nFileOffset as usize) };
    ofn.nFileExtension = unsafe { wide_offset_to_ansi(&file, wide_ofn.nFileExtension as usize) };
    BOOL(1)
}

unsafe fn call_original_a(save: bool, ofn: &mut OPENFILENAMEA) -> BOOL {
    let Ok(library) = (unsafe { LoadLibraryW(w!("comdlg32.dll")) }) else { return BOOL(0) };
    let name = if save { s!("GetSaveFileNameA") } else { s!("GetOpenFileNameA") };
    let Some(function) = (unsafe { GetProcAddress(library, name) }) else { return BOOL(0) };
    let function: unsafe extern "system" fn(*mut OPENFILENAMEA) -> BOOL = unsafe { std::mem::transmute(function) };
    unsafe { function(ofn) }
}

/// ANSI bytes in the system code page to UTF-16 (without a terminator).
fn ansi(bytes: &[u8]) -> Vec<u16> {
    let count = unsafe { MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None) };
    if count <= 0 {
        return Vec::new();
    }
    let mut wide = vec![0u16; count as usize];
    unsafe { MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, Some(&mut wide)) };
    wide
}

unsafe fn ansi_single(p: windows::core::PCSTR) -> Option<Vec<u16>> {
    if p.is_null() {
        return None;
    }
    let mut length = 0usize;
    while length < 4096 && unsafe { *p.0.add(length) as u8 } != 0 {
        length += 1;
    }
    let bytes = unsafe { std::slice::from_raw_parts(p.0 as *const u8, length) };
    let mut wide = ansi(bytes);
    wide.push(0);
    Some(wide)
}

unsafe fn ansi_double(p: windows::core::PCSTR) -> Option<Vec<u16>> {
    if p.is_null() {
        return None;
    }
    let mut length = 0usize;
    loop {
        if length > 64 * 1024 {
            break;
        }
        let a = unsafe { *p.0.add(length) as u8 };
        let b = unsafe { *p.0.add(length + 1) as u8 };
        if a == 0 && b == 0 {
            length += 2;
            break;
        }
        length += 1;
    }
    let bytes = unsafe { std::slice::from_raw_parts(p.0 as *const u8, length) };
    // (the filter is ANSI in the system code page; convert the whole double-null run)
    let count = unsafe { MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None) };
    if count <= 0 {
        return Some(vec![0, 0]);
    }
    let mut out = vec![0u16; count as usize];
    unsafe { MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, Some(&mut out)) };
    Some(out)
}

fn single_length(wide: &[u16]) -> usize {
    wide.iter().position(|&c| c == 0).map_or(wide.len(), |end| end + 1)
}

fn double_length(wide: &[u16]) -> usize {
    let mut index = 0usize;
    while index + 1 < wide.len() {
        if wide[index] == 0 && wide[index + 1] == 0 {
            return index + 2;
        }
        index += 1;
    }
    wide.len()
}

unsafe fn wide_offset_to_ansi(wide: &[u16], offset: usize) -> u16 {
    let offset = offset.min(wide.len());
    let count = unsafe { WideCharToMultiByte(CP_ACP, 0, &wide[..offset], None, PCSTR::null(), None) };
    count.max(0).min(u16::MAX as i32) as u16
}

// -------------------------------------------------------------------------------------------------
// Small string helpers

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn pwstr_string(p: PWSTR, capacity: usize) -> String {
    if p.is_null() || capacity == 0 {
        return String::new();
    }
    let mut length = 0usize;
    while length < capacity && unsafe { *p.0.add(length) } != 0 {
        length += 1;
    }
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p.0, length) })
}

unsafe fn pcwstr_string(p: PCWSTR) -> String {
    if p.is_null() {
        String::new()
    } else {
        unsafe { p.to_string() }.unwrap_or_default()
    }
}

unsafe fn write_string(destination: PWSTR, capacity: usize, text: &str) -> bool {
    if destination.is_null() || capacity == 0 {
        return text.is_empty();
    }
    let mut index = 0usize;
    for unit in text.encode_utf16() {
        if index + 1 >= capacity {
            return false;
        }
        unsafe { *destination.0.add(index) = unit };
        index += 1;
    }
    unsafe { *destination.0.add(index) = 0 };
    true
}
