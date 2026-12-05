//! rustyfiles as the Open / Save dialog. This DLL is registered (per user, HKCU) as the COM
//! server of Windows' FileOpenDialog and FileSaveDialog classes, so apps that ask Windows for
//! the common file dialog load it.
//!
//! Each object wraps Windows' real dialog (taken straight from comdlg32.dll, whatever the
//! registry says): every call the app makes is recorded and passed on to it. `Show` asks
//! rustyfiles (see `ipc`); if the app added its own controls to the dialog, or rustyfiles
//! can't be reached, the real dialog is shown instead, already set up exactly as the app asked.

#![allow(non_snake_case)]

pub mod proto;
#[cfg(windows)]
// (in tests the picker is answered in place, see `com::tests`)
#[cfg_attr(test, allow(dead_code))]
mod ipc;

/// Programs that ask Windows' old dialog APIs (`GetOpenFileName`, `SHBrowseForFolder`) never load
/// the COM class: this hook pulls the DLL into them and points those imports at the picker.
#[cfg(windows)]
mod legacy;

/// One line to `%LOCALAPPDATA%/rustyfiles/dialog.log` (kept under 256 KB): which app asked,
/// whether rustyfiles answered, and how the app read the result. For diagnosing apps.
pub(crate) fn log(line: &str) {
    use std::io::Write;
    let Some(base) = std::env::var_os("LOCALAPPDATA") else { return };
    let dir = std::path::PathBuf::from(base).join("rustyfiles");
    let path = dir.join("dialog.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 256 << 10) {
        let _ = std::fs::remove_file(&path);
    }
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let app = std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default();
        let _ = writeln!(f, "{secs} {app}[{}] dll {}-{} {line}", std::process::id(), env!("CARGO_PKG_VERSION"), env!("RUSTYFILES_COMMIT"));
    }
}

#[cfg(windows)]
pub use com::*;

#[cfg(windows)]
mod com {
    use std::cell::{Cell, RefCell};
    use std::ffi::c_void;
    use std::rc::Rc;

    use windows::Win32::Foundation::{
        CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_NOINTERFACE, E_POINTER, E_UNEXPECTED, ERROR_CANCELLED, HWND,
        PROPERTYKEY, S_FALSE, S_OK,
    };
    use windows::Win32::System::Com::StructuredStorage::{
        PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0, PropVariantClear, PropVariantToString,
    };
    use windows::Win32::System::Com::{CoTaskMemAlloc, CoTaskMemFree, IBindCtx, IClassFactory, IClassFactory_Impl};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
    use windows::Win32::System::Variant::VT_LPWSTR;
    use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
    use windows::Win32::UI::Shell::Common::{COMDLG_FILTERSPEC, ITEMIDLIST};
    use windows::Win32::UI::Shell::PropertiesSystem::{
        GPS_READWRITE, IPropertyDescription, IPropertyDescriptionList, IPropertyStore, PSCoerceToCanonicalValue, PSCreateMemoryPropertyStore,
        PDTF_ISINNATE, PSGetPropertyKeyFromName, SHGetPropertyStoreFromParsingName,
    };
    use windows::Win32::UI::Shell::*;
    use windows::Win32::System::Ole::IOleWindow;
    use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
    use windows::core::{GUID, HRESULT, IUnknown, Interface, PCWSTR, PWSTR, Ref, Result, implement, interface, w};
    use windows_core::{BOOL as WBOOL, IUnknownImpl as _, IUnknown_Vtbl};

    use crate::proto::{
        CDCS_ENABLEDVISIBLE, CollectedProperty, Control, ControlItem, ControlKind, DialogAnswer, Filter, Mode, PickEvent, PickUpdate, Place,
        Request,
    };

    /// How long to wait before offering a pick to the app again after its OnFileOk said S_FALSE: Firefox's input protection waits
    /// `security.notification_enable_delay`, 500 ms out of the box, after the first folder.
    const SECOND_OFFER_MS: u64 = 700;

    type DllGetClassObjectFn = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;

    /// comdlg32.dll's own `DllGetClassObject` (our HKCU registration would otherwise point CoCreateInstance back at us).
    fn comdlg32_class_object() -> Result<DllGetClassObjectFn> {
        unsafe {
            let lib = LoadLibraryW(w!("comdlg32.dll"))?;
            let f = GetProcAddress(lib, windows::core::s!("DllGetClassObject")).ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            Ok(std::mem::transmute::<unsafe extern "system" fn() -> isize, DllGetClassObjectFn>(f))
        }
    }

    /// Windows' own dialog class, from comdlg32.dll directly.
    fn real_dialog(clsid: &GUID) -> Result<IFileDialog> {
        unsafe {
            let f = comdlg32_class_object()?;
            let mut factory: *mut c_void = std::ptr::null_mut();
            f(clsid, &IClassFactory::IID, &mut factory).ok()?;
            let factory = IClassFactory::from_raw(factory);
            factory.CreateInstance::<Option<&IUnknown>, IFileDialog>(None)
        }
    }

    fn wstr(p: &PCWSTR) -> String {
        if p.is_null() { String::new() } else { unsafe { p.to_string().unwrap_or_default() } }
    }

    fn co_string(s: &str) -> Result<PWSTR> {
        let w: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let p = CoTaskMemAlloc(w.len() * 2) as *mut u16;
            if p.is_null() {
                return Err(E_FAIL.into());
            }
            std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
            Ok(PWSTR(p))
        }
    }

    fn item_path(item: &IShellItem) -> Option<String> {
        unsafe {
            let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const c_void));
            s
        }
    }

    /// The name a folder is kept by for the picker: its file-system path, or for a shell folder
    /// without one (a phone's storage) its desktop-absolute parsing name, which the picker takes
    /// back with `SHCreateItemFromParsingName`.
    fn item_folder_name(item: &IShellItem) -> Option<String> {
        item_path(item).or_else(|| unsafe {
            let p = item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const c_void));
            s
        })
    }

    /// An app's `IFileSaveDialog::ApplyProperties` after rustyfiles picked the file: every value
    /// of the app's property store is put on the picked item and committed.
    fn apply_properties(item: &IShellItem, properties: &IPropertyStore) -> Result<()> {
        let path = item_path(item).ok_or_else(|| windows::core::Error::from(E_FAIL))?;
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let target: IPropertyStore = unsafe {
            SHGetPropertyStoreFromParsingName(
                PCWSTR(wide.as_ptr()),
                None::<&windows::Win32::System::Com::IBindCtx>,
                GPS_READWRITE,
            )
            .inspect_err(|e| crate::log(&format!("apply: open {path:?} for writing failed {e:?}")))?
        };
        let count = unsafe { properties.GetCount()? };
        crate::log(&format!("apply: {path:?}, {count} propert(ies)"));
        for i in 0..count {
            let mut key = PROPERTYKEY::default();
            unsafe { properties.GetAt(i, &mut key)? };
            let mut value = unsafe { properties.GetValue(&key)? };
            let set = unsafe { target.SetValue(&key, &value) };
            let _ = unsafe { PropVariantClear(&mut value) };
            set?;
        }
        unsafe { target.Commit()? };
        Ok(())
    }

    /// A `PWSTR` the property system allocated, as a string (the memory is freed here).
    fn pwstr_string(p: Result<PWSTR>) -> String {
        let Ok(p) = p else { return String::new() };
        let s = unsafe { p.to_string() }.unwrap_or_default();
        unsafe { CoTaskMemFree(Some(p.0 as *const c_void)) };
        s
    }

    /// A string as a `PROPVARIANT` (`VT_LPWSTR`), the form a property store takes and copies.
    fn propvariant_string(s: &str) -> Result<PROPVARIANT> {
        let mem = co_string(s)?;
        Ok(PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_LPWSTR,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 { pwszVal: mem },
                }),
            },
        })
    }

    /// One property's value in the app's store, as text (none when it is absent or not a string).
    fn property_string(store: &IPropertyStore, canonical: &str) -> Option<String> {
        let wide: Vec<u16> = canonical.encode_utf16().chain(std::iter::once(0)).collect();
        let mut key = PROPERTYKEY::default();
        unsafe { PSGetPropertyKeyFromName(PCWSTR(wide.as_ptr()), &mut key) }.ok()?;
        let mut value = unsafe { store.GetValue(&key) }.ok()?;
        let mut buf = [0u16; 512];
        let read = unsafe { PropVariantToString(&value, &mut buf) };
        let _ = unsafe { PropVariantClear(&mut value) };
        read.ok()?;
        let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }

    /// The property types a collected field can carry: the ones the property system reads and
    /// writes as text (`PropVariantToString` / `PropVariantChangeType`), and a string vector
    /// ("a; b" in the field).
    fn collected_type_supported(vt: u16) -> bool {
        // VT_I2, VT_I4, VT_R4, VT_R8, VT_DATE, VT_BOOL, VT_I1, VT_UI1, VT_UI2, VT_UI4, VT_I8,
        // VT_UI8, VT_INT, VT_UINT, VT_LPSTR, VT_LPWSTR, VT_FILETIME, VT_VECTOR | VT_LPWSTR
        matches!(vt, 2..=5 | 7 | 11 | 16..=23 | 30 | 31 | 64 | 0x101F)
    }

    /// One collected field, or none where Windows' dialog gives no field: a property whose type has
    /// no text form, or an innate (read-only) one. A hosted picker's default list carries
    /// `System.Security.EncryptionOwners`, which is innate; Windows' dialog does not offer a field
    /// for it, and neither does ours.
    fn collected_property(desc: &IPropertyDescription, properties: Option<&IPropertyStore>) -> Option<CollectedProperty> {
        let vt = unsafe { desc.GetPropertyType() }.ok()?;
        if !collected_type_supported(vt) {
            return None;
        }
        let flags = unsafe { desc.GetTypeFlags(PDTF_ISINNATE) }.ok()?;
        if flags.contains(PDTF_ISINNATE) {
            return None;
        }
        let canonical = pwstr_string(unsafe { desc.GetCanonicalName() });
        if canonical.is_empty() {
            return None;
        }
        let label = pwstr_string(unsafe { desc.GetDisplayName() });
        let invitation = pwstr_string(unsafe { desc.GetEditInvitation() });
        let value = properties.and_then(|s| property_string(s, &canonical)).unwrap_or_default();
        Some(CollectedProperty {
            canonical: canonical.clone(),
            label: if label.is_empty() { canonical } else { label },
            invitation,
            value,
            vt: u32::from(vt),
        })
    }

    /// The `PROPVARIANT` for what the user typed into a collected field of type `vt`: the
    /// property system's own coercion turns the text into the property's canonical type (a date
    /// in the system's date text, a number, a Boolean, a file time, a `;`-separated string
    /// vector), the same call its property field uses. An empty or unreadable text for a type
    /// with no empty value is left out (the app's own value stays).
    fn propvariant_typed(key: &PROPERTYKEY, text: &str, vt: u32) -> Option<PROPVARIANT> {
        let mut value = propvariant_string(text).ok()?;
        if vt == 0 || vt == u32::from(VT_LPWSTR.0) {
            return Some(value);
        }
        let coerced = unsafe { PSCoerceToCanonicalValue(key, &mut value) }.is_ok();
        if coerced {
            Some(value)
        } else {
            unsafe { let _ = PropVariantClear(&mut value); }
            None
        }
    }

    /// The store `GetProperties` answers with once the user filled the collected fields: every
    /// value the app gave, with what the user typed on top. `None` when the copy fails (the
    /// app's own store is then left as it was).
    fn with_collected(app: Option<IPropertyStore>, edits: &[CollectedProperty]) -> Option<IPropertyStore> {
        let mut raw: *mut c_void = std::ptr::null_mut();
        unsafe { PSCreateMemoryPropertyStore(&IPropertyStore::IID, &mut raw) }.ok()?;
        let out = unsafe { IPropertyStore::from_raw(raw) };
        if let Some(app) = app.as_ref() {
            let count = unsafe { app.GetCount() }.unwrap_or(0);
            for i in 0..count {
                let mut key = PROPERTYKEY::default();
                if unsafe { app.GetAt(i, &mut key) }.is_err() {
                    continue;
                }
                let Ok(mut value) = (unsafe { app.GetValue(&key) }) else { continue };
                let set = unsafe { out.SetValue(&key, &value) };
                let _ = unsafe { PropVariantClear(&mut value) };
                if set.is_err() {
                    continue;
                }
            }
        }
        for edit in edits {
            let wide: Vec<u16> = edit.canonical.encode_utf16().chain(std::iter::once(0)).collect();
            let mut key = PROPERTYKEY::default();
            if unsafe { PSGetPropertyKeyFromName(PCWSTR(wide.as_ptr()), &mut key) }.is_err() {
                continue;
            }
            let Some(mut value) = propvariant_typed(&key, &edit.value, edit.vt) else { continue };
            let set = unsafe { out.SetValue(&key, &value) };
            let _ = unsafe { PropVariantClear(&mut value) };
            if set.is_err() {
                crate::log(&format!("collect: setting {:?} failed", edit.canonical));
            }
        }
        unsafe { out.Commit() }.ok()?;
        Some(out)
    }

    /// `SetClientGuid`'s GUID as the key a dialog's remembered folder is kept under (Windows'
    /// own text form; case does not matter).
    fn guid_key(g: &GUID) -> String {
        format!(
            "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            g.data1,
            g.data2,
            g.data3,
            g.data4[0],
            g.data4[1],
            g.data4[2],
            g.data4[3],
            g.data4[4],
            g.data4[5],
            g.data4[6],
            g.data4[7]
        )
    }

    /// The name Windows shows for a shell item (a place's title in the navigation pane).
    fn item_name(item: &IShellItem) -> String {
        unsafe {
            let Ok(p) = item.GetDisplayName(SIGDN_NORMALDISPLAY) else { return String::new() };
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const c_void));
            s
        }
    }

    fn parsing_name(item: &IShellItem) -> Option<String> {
        unsafe {
            let p = item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const c_void));
            s
        }
    }

    fn name_of_parsing(name: &str) -> Option<IShellItem> {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            SHCreateItemFromParsingName::<_, _, IShellItem>(
                PCWSTR(wide.as_ptr()),
                None::<&IBindCtx>,
            )
            .ok()
        }
    }

    fn leads_to(child: &str, target: &str) -> bool {
        let (child, target) = (child.to_lowercase(), target.to_lowercase());
        target == child
            || target
                .strip_prefix(&child)
                .is_some_and(|rest| rest.starts_with('\\'))
    }

    /// The child of `item` that is `target` or one of the folders above it, as the shell lists it.
    fn child_toward(item: &IShellItem, target: &str) -> Option<IShellItem> {
        let en: IEnumShellItems = unsafe { item.BindToHandler(None, &BHID_EnumItems).ok()? };
        loop {
            let mut buf: [Option<IShellItem>; 32] = Default::default();
            let mut got = 0u32;
            let _ = unsafe { en.Next(&mut buf, Some(&mut got)) };
            if got == 0 {
                return None;
            }
            for c in buf.into_iter().take(got as usize).flatten() {
                if parsing_name(&c).is_some_and(|name| leads_to(&name, target)) {
                    return Some(c);
                }
            }
            if got < 32 {
                return None;
            }
        }
    }

    /// A shell item the shell does not parse back by its own name (a phone's storage and files):
    /// find the nearest folder above it that does parse, then walk down its children.
    fn walk_item(target: &str) -> Option<IShellItem> {
        let target = target.trim();
        let mut cut = target.len();
        let mut found = None;
        for _ in 0..12 {
            cut = target[..cut].rfind('\\')?;
            let above = &target[..cut];
            if above.len() < 3 || above.ends_with('\\') || above.ends_with('?') {
                continue;
            }
            if let Some(item) = name_of_parsing(above) {
                found = Some(item);
                break;
            }
        }
        let mut item = found?;
        for _ in 0..64 {
            let here = parsing_name(&item)?;
            if here.eq_ignore_ascii_case(target) {
                return Some(item);
            }
            item = child_toward(&item, target)?;
        }
        None
    }

    /// A shell item for a path; a file being saved may not exist yet. Such a file is parsed with
    /// a bind context in create mode, as Windows' own Save dialog does: the item is a real file
    /// system item (windows::Win32::System::SystemServices::SFGAO_FILESYSTEM), which print drivers check ("Microsoft Print to PDF" fell
    /// back to its own "Print to file" prompt with the bare ID list made below).
    fn item_for(path: &str) -> Result<IShellItem> {
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            if let Ok(i) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide.as_ptr()), None) {
                return Ok(i);
            }
            if let Ok(bc) = windows::Win32::System::Com::CreateBindCtx(0) {
                let opts = windows::Win32::System::Com::BIND_OPTS {
                    cbStruct: std::mem::size_of::<windows::Win32::System::Com::BIND_OPTS>() as u32,
                    grfFlags: 0,
                    grfMode: windows::Win32::System::Com::STGM_CREATE.0,
                    dwTickCountDeadline: 0,
                };
                if bc.SetBindOptions(&opts).is_ok() {
                    if let Ok(i) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide.as_ptr()), &bc) {
                        return Ok(i);
                    }
                }
            }
            if let Some(i) = walk_item(path) {
                return Ok(i);
            }
            let pidl = SHSimpleIDListFromPath(PCWSTR(wide.as_ptr()));
            if pidl.is_null() {
                return Err(E_FAIL.into());
            }
            let r = SHCreateItemFromIDList::<IShellItem>(pidl);
            CoTaskMemFree(Some(pidl as *const c_void));
            r
        }
    }

    /// A shell PIDL the shell allocated (freed on drop).
    struct Pidl(*mut ITEMIDLIST);
    impl Drop for Pidl {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CoTaskMemFree(Some(self.0 as *const c_void)) };
            }
        }
    }

    fn parse_pidl(path: &str) -> Option<Pidl> {
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        unsafe { SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut pidl, 0, None) }.ok()?;
        (!pidl.is_null()).then_some(Pidl(pidl))
    }

    /// One listing's folder, bound once: its children are parsed by name inside it.
    struct ChildFolder {
        pidl: Pidl,
        folder: IShellFolder,
    }

    fn child_folder(path: &str) -> Option<ChildFolder> {
        let pidl = parse_pidl(path)?;
        let folder: IShellFolder = unsafe { SHGetDesktopFolder().ok()?.BindToObject(pidl.0, None).ok()? };
        Some(ChildFolder { pidl, folder })
    }

    /// The item for one child of `parent`, parsed by its name there. Walking every full path
    /// from the desktop down (`SHCreateItemFromParsingName`) took ~3 ms an item: a 20,000-name
    /// `IShellItemFilter` pass took a minute. `None`: the folder did not parse the name, and the
    /// caller parses the full path as before.
    fn child_item(parent: &ChildFolder, path: &str) -> Option<IShellItem> {
        let name = std::path::Path::new(path).file_name()?;
        let wide: Vec<u16> = name.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
        let mut child: *mut ITEMIDLIST = std::ptr::null_mut();
        unsafe {
            parent.folder.ParseDisplayName(HWND::default(), None, PCWSTR(wide.as_ptr()), None, &mut child, std::ptr::null_mut()).ok()?;
        }
        let child = Pidl(child);
        unsafe { SHCreateItemWithParent(Some(parent.pidl.0 as *const ITEMIDLIST), &parent.folder, child.0) }.ok()
    }

    /// The list Windows' dialog answers with when nothing is selected: an `IShellItemArray`
    /// whose count is zero. The shell has no helper that makes an empty one (both
    /// `SHCreateShellItemArray` and `SHCreateShellItemArrayFromIDLists` refuse zero items).
    #[implement(IShellItemArray)]
    struct NoItems;

    impl IShellItemArray_Impl for NoItems_Impl {
        fn BindToHandler(&self, _: Ref<IBindCtx>, _: *const GUID, _: *const GUID, _: *mut *mut c_void) -> Result<()> {
            Err(windows::Win32::Foundation::E_NOTIMPL.into())
        }
        fn GetPropertyStore(&self, _: windows::Win32::UI::Shell::PropertiesSystem::GETPROPERTYSTOREFLAGS, _: *const GUID, _: *mut *mut c_void) -> Result<()> {
            Err(windows::Win32::Foundation::E_NOTIMPL.into())
        }
        fn GetPropertyDescriptionList(&self, _: *const PROPERTYKEY, _: *const GUID, _: *mut *mut c_void) -> Result<()> {
            Err(windows::Win32::Foundation::E_NOTIMPL.into())
        }
        fn GetAttributes(
            &self,
            _: SIATTRIBFLAGS,
            _: windows::Win32::System::SystemServices::SFGAO_FLAGS,
        ) -> Result<windows::Win32::System::SystemServices::SFGAO_FLAGS> {
            Ok(windows::Win32::System::SystemServices::SFGAO_FLAGS(0))
        }
        fn GetCount(&self) -> Result<u32> {
            Ok(0)
        }
        fn GetItemAt(&self, _: u32) -> Result<IShellItem> {
            Err(windows::Win32::Foundation::E_BOUNDS.into())
        }
        fn EnumItems(&self) -> Result<IEnumShellItems> {
            Err(windows::Win32::Foundation::E_NOTIMPL.into())
        }
    }

    /// The picked paths as an item array, each item made as [`item_for`] makes one: a real item of the file system.
    ///
    /// WHY (issue 1107: Free Download Manager, a Qt 6 app, took no folder from rustyfiles' picker: "dialog.log: GetResults -> ok",
    /// and the path box kept the old folder). The array was made of bare ID lists (`SHSimpleIDListFromPath`), which carry no
    /// attributes: Qt's dialog code asks each item whether it is a file system item (SFGAO_FILESYSTEM) before it reads its path, got
    /// no, and read nothing. Windows' own dialog gives real items, as `GetResult` here already did (print drivers check the same).
    fn items_for(paths: &[String]) -> Result<IShellItemArray> {
        if paths.is_empty() {
            return Ok(NoItems.into());
        }
        let mut pidls: Vec<*mut ITEMIDLIST> = Vec::new();
        for p in paths {
            // (the item's own ID list; a bare one only where the item cannot be made)
            let pidl = item_for(p).ok().and_then(|i| unsafe { SHGetIDListFromObject(&i) }.ok()).unwrap_or_else(|| {
                let wide: Vec<u16> = p.encode_utf16().chain(std::iter::once(0)).collect();
                unsafe { SHSimpleIDListFromPath(PCWSTR(wide.as_ptr())) }
            });
            if !pidl.is_null() {
                pidls.push(pidl);
            }
        }
        let consts: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| *p as *const _).collect();
        let r = unsafe { SHCreateShellItemArrayFromIDLists(&consts) };
        for p in pidls {
            unsafe { CoTaskMemFree(Some(p as *const c_void)) };
        }
        r
    }

    /// RF_DIALOG_TRACE=1: every call the app makes, to dialog.log (diagnosing an app).
    fn trace_on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("RF_DIALOG_TRACE").is_some())
    }

    fn trace(call: &str) {
        if trace_on() {
            crate::log(&format!("call {call}"));
        }
    }

    pub(crate) fn exe_name() -> String {
        std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default()
    }

    /// What the picker says is on screen while `Show` runs: the answers to the dialog's getters,
    /// which Windows' own (never shown) object cannot give.
    #[derive(Default, Clone)]
    struct Live {
        folder: String,
        selection: Vec<String>,
        file_name: String,
        type_index: u32,
    }

    #[derive(Default)]
    struct State {
        options: FILEOPENDIALOGOPTIONS,
        title: String,
        ok_label: String,
        /// `SetCancelButtonLabel` (IFileDialog2): the picker's Cancel button says this.
        cancel_label: String,
        /// `SetFileNameLabel`: the picker's name field says this.
        file_name_label: String,
        filters: Vec<Filter>,
        type_index: u32,
        default_ext: String,
        folder: Option<String>,
        default_folder: Option<String>,
        file_name: String,
        /// The controls the app added with `IFileDialogCustomize`, in its order. The real dialog
        /// object keeps the authoritative state; this is what the picker is told to draw.
        controls: Vec<Control>,
        sinks: Vec<(u32, IFileDialogEvents)>,
        /// The properties the app gave with SetProperties (a save dialog hands them back).
        properties: Option<IPropertyStore>,
        /// `SetCollectedProperties`: the properties the Save dialog shows fields for and hands
        /// back in `GetProperties` (string-valued ones; the real dialog keeps its own copy for
        /// the fallback).
        collected: Option<IPropertyDescriptionList>,
        /// `SetFilter`: the app's item filter. The picker asks, over the pipe, which items each
        /// folder's listing hides.
        filter: Option<IShellItemFilter>,
        /// Picked in rustyfiles (None: not shown by us, the real dialog has the answer).
        result: Option<Vec<String>>,
        /// `Close` while `Show` runs: the HRESULT `Show` must answer with, and the picker is told
        /// to close. Cleared when a new `Show` starts.
        closed: Option<HRESULT>,
        /// While the app's event sinks are asked what they do with a selection (`folder_label`): the path that is "selected".
        probe: Option<String>,
        /// While `Show` runs: the window that owns it, which is what the dialog's window is as far as the app can tell (`IOleWindow`).
        showing_owner: Option<isize>,
        /// While `Show` runs: what the picker has on screen, for `GetFolder`, `GetResults`, ...
        live: Option<Live>,
        /// While `Show` runs: the picker's own window, once it has reported it (`PickEvent::Window`).
        picker_hwnd: Option<isize>,
        /// Whether the opening events were sent for this Show; a later fallback must not send
        /// Windows' own opening round again.
        opening_events_done: bool,
        /// While `Show` runs: the pipe to the picker, so a setter the app calls can update what is on screen.
        update_pipe: Option<isize>,
        /// `AddPlace`: the app's places in the navigation pane, in its order.
        places: Vec<Place>,
        /// `SetNavigationRoot`: navigation stays in this folder and below (empty: no limit).
        navigation_root: String,
        /// `SetClientGuid`: the dialog's state is remembered under this GUID (empty: the app's
        /// name is the key).
        client_guid: String,
        /// `ClearClientData`: the remembered folder is forgotten when the picker opens.
        clear_client_data: bool,
        /// `IFileDialogPrivate_W10`'s options, if Windows' dialog under the wrapper has no private interface to keep them.
        private_options: u32,
    }

    /// Windows' private extension of the file dialog (undocumented, Windows 10 and later), the part of it
    /// apps use directly: FreeCAD's Save dialog reads and sets its options to stop filter lists from showing
    /// every extension. The methods are passed on to Windows' dialog; our picker has its own controls, so
    /// hiding or enabling Windows' ones changes nothing it shows. PickerHost.exe gets Windows' own object
    /// for this IID instead: its private interface keeps growing methods (see `REAL_DIALOGS`).
    #[interface("9EA5491C-89C8-4BEF-93D3-7F665FB82A33")]
    unsafe trait IFileDialogPrivateW10: IUnknown {
        fn HideControlsForHostedPickerProviderApp(&self) -> HRESULT;
        fn EnableControlsForHostedPickerProviderApp(&self) -> HRESULT;
        fn GetPrivateOptions(&self, options: *mut u32) -> HRESULT;
        fn SetPrivateOptions(&self, options: u32) -> HRESULT;
    }

    // not agile: Windows' dialog answers no to IAgileObject and IMarshal, so apps in another apartment get COM's proxy as they do with it
    #[implement(IFileOpenDialog, IFileSaveDialog, IFileDialog2, IFileDialogCustomize, IOleWindow, windows::Win32::System::Ole::IObjectWithSite, IFileDialogPrivateW10, Agile = false)]
    pub struct Dialog {
        save: bool,
        real: IFileDialog,
        st: RefCell<State>,
        /// During a fallback after our opening events: how many sinks still have to see the
        /// suppressed opening `OnSelectionChange`.
        suppress_opening: Rc<Cell<usize>>,
    }

    impl Dialog {
        /// The paths picked, copied out: the state's borrow is over before a Shell call made with them.
        ///
        /// WHY (issue 1126, a private review: "GetResult, GetResults, GetSelectedItems, GetFolder, and GetCurrentSelection hold
        /// self.st.borrow() across Shell/COM item_for/items_for calls"). A borrow taken in an `if let` lives through its whole
        /// block. A Shell call made there can come back into this dialog (a Shell extension, the app's own event sink), and a
        /// `borrow_mut` then panics, inside the app that asked for the dialog.
        fn picked(&self) -> Option<Vec<String>> {
            self.st.borrow().result.clone()
        }

        fn first_picked(&self) -> Option<String> {
            self.st.borrow().result.as_ref().and_then(|r| r.first().cloned())
        }
    }

    /// Windows' dialog is told to forget the relays this wrapper gave it before the wrapper goes (issue 1126: a relay holds the
    /// wrapper's address without a count, see `Relay`; Windows' dialog could outlive the wrapper while a caller still holds it and
    /// call a relay that points at freed memory). Each app sink still advised is unadvised here.
    impl Drop for Dialog {
        fn drop(&mut self) {
            let cookies: Vec<u32> = self.st.get_mut().sinks.drain(..).map(|(c, _)| c).collect();
            for c in cookies {
                // SAFETY: `real` is alive until this struct is gone, and the cookie came from its own Advise
                let _ = unsafe { self.real.Unadvise(c) };
            }
        }
    }

    /// The interfaces a [`Dialog`] has a table for, with the number of entries in each.
    const TABLES: [(GUID, usize); 8] = [
        (IUnknown::IID, size_of::<windows_core::IInspectable_Vtbl>() / size_of::<usize>()),
        (IFileOpenDialog::IID, size_of::<IFileOpenDialog_Vtbl>() / size_of::<usize>()),
        (IFileSaveDialog::IID, size_of::<IFileSaveDialog_Vtbl>() / size_of::<usize>()),
        (IFileDialog2::IID, size_of::<IFileDialog2_Vtbl>() / size_of::<usize>()),
        (IFileDialogCustomize::IID, size_of::<IFileDialogCustomize_Vtbl>() / size_of::<usize>()),
        (IOleWindow::IID, size_of::<windows::Win32::System::Ole::IOleWindow_Vtbl>() / size_of::<usize>()),
        (windows::Win32::System::Ole::IObjectWithSite::IID, size_of::<windows::Win32::System::Ole::IObjectWithSite_Vtbl>() / size_of::<usize>()),
        (IFileDialogPrivateW10::IID, size_of::<IFileDialogPrivateW10_Vtbl>() / size_of::<usize>()),
    ];

    /// Our copies of the tables, one per original: `[original table, QueryInterface without IInspectable, the rest of the original]`.
    static COPIES: std::sync::Mutex<Vec<(usize, usize)>> = std::sync::Mutex::new(Vec::new());

    /// The dialog object Windows' class made for each of ours, by each interface pointer we hand out.
    /// PickerHost.exe's private picker interfaces live on Windows' object and are far larger than the
    /// few an app sees (`IFileDialogPrivate_W10` keeps growing methods); it gets Windows' own.
    /// (raw pointers: the map outlives apartments, and COM calls stay on the dialog's own)
    static REAL_DIALOGS: std::sync::Mutex<Vec<(usize, usize)>> = std::sync::Mutex::new(Vec::new());

    fn real_for(this: *mut c_void) -> Option<IUnknown> {
        let map = REAL_DIALOGS.lock().unwrap_or_else(|e| e.into_inner());
        map.iter().rev().find(|(p, _)| *p == this as usize).map(|&(_, real)| {
            // the map keeps one reference; the caller gets its own
            let borrowed = unsafe { IUnknown::from_raw(real as *mut c_void) };
            let owned = borrowed.clone();
            std::mem::forget(borrowed);
            owned
        })
    }

    fn register_real(this: *const c_void, real: &IUnknown) {
        let mut map = REAL_DIALOGS.lock().unwrap_or_else(|e| e.into_inner());
        let owned = real.clone();
        map.push((this as usize, owned.as_raw() as usize));
        std::mem::forget(owned); // the map holds the reference now
        // (a short memory: dialogs are made one at a time, and a stale address must not win)
        if map.len() > 32 {
            for (_, old) in map.drain(..16) {
                drop(unsafe { IUnknown::from_raw(old as *mut c_void) });
            }
        }
    }

    thread_local! {
        /// While `make` probes its own interfaces: those probes must get our objects, not Windows' ones.
        static IN_MAKE: Cell<bool> = const { Cell::new(false) };
    }

    fn is_picker_host() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| exe_name().eq_ignore_ascii_case("PickerHost.exe"))
    }

    /// The interfaces an app drives the dialog through: PickerHost gets ours for these, so `Show` opens
    /// rustyfiles. Everything else (Windows' private picker interfaces and whatever else its object has)
    /// it gets from Windows' object, untouched.
    fn is_public_dialog_interface(iid: &GUID) -> bool {
        [
            IUnknown::IID,
            IFileDialog::IID,
            IFileOpenDialog::IID,
            IFileSaveDialog::IID,
            IFileDialog2::IID,
            IFileDialogCustomize::IID,
            IOleWindow::IID,
            windows::Win32::System::Ole::IObjectWithSite::IID,
        ]
        .contains(iid)
    }

    /// QueryInterface of the copied tables: no to IInspectable, PickerHost's private interfaces from
    /// Windows' dialog object, the original's answer otherwise.
    unsafe extern "system" fn query_without_inspectable(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        unsafe {
            if !iid.is_null() && *iid == windows::core::IInspectable::IID {
                if !out.is_null() {
                    *out = std::ptr::null_mut();
                }
                return E_NOINTERFACE;
            }
            let in_make = IN_MAKE.with(|c| c.get());
            if !in_make && !iid.is_null() && !out.is_null() && is_picker_host() && !is_public_dialog_interface(&*iid) {
                if let Some(real) = real_for(this) {
                    let hr = real.query(iid, out);
                    if trace_on() {
                        crate::log(&format!("qi real {:?} -> {:08X}", *iid, hr.0));
                    }
                    if hr.is_ok() {
                        return hr;
                    }
                }
            }
            let table = *(this as *const *const usize);
            let original = *table.sub(1) as *const usize;
            let query: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT = std::mem::transmute(*original);
            let hr = query(this, iid, out);
            if trace_on() {
                let iid = if iid.is_null() { "null".to_string() } else { format!("{:?}", *iid) };
                crate::log(&format!("qi {iid} -> {:08X}", hr.0));
            }
            hr
        }
    }

    /// A new dialog as COM sees it. `#[implement]` makes every object an IInspectable, Windows' dialog is not one, and .NET's
    /// WinRT layer (CsWinRT) wraps an IInspectable as a WinRT object that then won't cast to IFileOpenDialog (issue 589,
    /// SyncFolders: "Invalid cast from 'WinRT.IInspectable'"). So each of its tables is swapped for a copy that says no to it.
    fn make(save: bool) -> Result<IUnknown> {
        let dialog = Dialog::new(save)?;
        let real: IUnknown = dialog.real.cast::<IUnknown>()?;
        let unk: IUnknown = dialog.into();
        struct InMake(bool);
        impl InMake {
            fn new() -> Self {
                IN_MAKE.with(|c| c.set(true));
                Self(true)
            }
        }
        impl Drop for InMake {
            fn drop(&mut self) {
                if self.0 {
                    IN_MAKE.with(|c| c.set(false));
                }
            }
        }
        let _in_make = InMake::new();
        let mut copies = COPIES.lock().unwrap_or_else(|e| e.into_inner());
        for (iid, len) in TABLES {
            let mut slot = std::ptr::null_mut();
            if unsafe { unk.query(&iid, &mut slot) }.is_err() || slot.is_null() {
                continue;
            }
            register_real(slot as *const c_void, &real);
            // the reference the query added goes back at once: `unk` keeps the object alive
            let field = unsafe { IUnknown::from_raw(slot) }.as_raw() as *mut usize;
            let table = unsafe { *field };
            if copies.iter().any(|&(_, copy)| copy == table) {
                continue; // two interfaces of one table (IFileDialog's chain)
            }
            let copy = match copies.iter().find(|&&(orig, _)| orig == table) {
                Some(&(_, copy)) => copy,
                None => {
                    let mut t = Vec::with_capacity(len + 1);
                    t.push(table);
                    t.push(query_without_inspectable as *const () as usize);
                    t.extend((1..len).map(|i| unsafe { *(table as *const usize).add(i) }));
                    let copy = unsafe { Box::leak(t.into_boxed_slice()).as_ptr().add(1) } as usize;
                    copies.push((table, copy));
                    copy
                }
            };
            unsafe { *field = copy };
        }
        Ok(unk)
    }

    impl Dialog {
        fn new(save: bool) -> Result<Dialog> {
            let real = real_dialog(if save { &FileSaveDialog } else { &FileOpenDialog })?;
            // Windows' defaults (a Save dialog asks before overwriting): an app that never calls
            // SetOptions relies on them
            let options = unsafe { real.GetOptions() }.unwrap_or_default();
            Ok(Dialog {
                save,
                real,
                st: RefCell::new(State { type_index: 1, options, ..Default::default() }),
                suppress_opening: Rc::new(Cell::new(0)),
            })
        }

        fn request(&self, owner: HWND) -> Request {
            let st = self.st.borrow();
            let mode = if st.options.0 & FOS_PICKFOLDERS.0 != 0 {
                Mode::Folder
            } else if self.save {
                Mode::Save
            } else {
                Mode::Open
            };
            let (file_dir, clean_file_name) = {
                let p = std::path::Path::new(&st.file_name);
                if p.is_absolute() {
                    (p.parent().map(|d| d.to_string_lossy().into_owned()), p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| st.file_name.clone()))
                } else {
                    (None, st.file_name.clone())
                }
            };
            let folder_from_app = st.folder.is_some() || file_dir.is_some();
            let folder = st
                .folder
                .clone()
                .or_else(|| st.default_folder.clone())
                .or(file_dir)
                .or_else(|| {
                    unsafe { self.real.GetFolder() }
                        .ok()
                        .and_then(|item| item_folder_name(&item))
                });
            Request {
                mode,
                multi: st.options.0 & FOS_ALLOWMULTISELECT.0 != 0,
                title: st.title.clone(),
                ok_label: st.ok_label.clone(),
                cancel_label: st.cancel_label.clone(),
                file_name_label: st.file_name_label.clone(),
                options: st.options.0 as u32,
                folder,
                file_name: clean_file_name,
                filters: st.filters.clone(),
                filter_index: st.type_index.max(1),
                default_ext: st.default_ext.trim_start_matches('.').to_string(),
                overwrite_prompt: self.save && st.options.0 & FOS_OVERWRITEPROMPT.0 != 0,
                owner: owner.0 as isize,
                app: exe_name(),
                folder_label: String::new(),
                folder_from_app: Some(folder_from_app),
                controls: st.controls.clone(),
                live_events: true,
                file_ok_events: true,
                has_filter: st.filter.is_some(),
                places: st.places.clone(),
                navigation_root: st.navigation_root.clone(),
                client_guid: st.client_guid.clone(),
                clear_client_data: st.clear_client_data,
                window_events: true,
                collected: if self.save { self.collected_props() } else { Vec::new() },
            }
        }

        /// `SetCollectedProperties`: the properties the Save dialog shows fields for, as the
        /// picker draws them. The field holds the value's text; `vt` says what the user's text is
        /// turned back into (`with_collected`). A type with no text form the property system can
        /// give (a binary blob) is left out. `fAppendDefault` is not applied, as Windows' own
        /// dialog added nothing for the types tried (a `.txt`'s Title came back empty).
        fn collected_props(&self) -> Vec<CollectedProperty> {
            let (list, properties) = {
                let st = self.st.borrow();
                (st.collected.clone(), st.properties.clone())
            };
            let Some(list) = list else { return Vec::new() };
            let mut out = Vec::new();
            let count = unsafe { list.GetCount() }.unwrap_or(0);
            for i in 0..count {
                let Ok(desc) = (unsafe { list.GetAt::<IPropertyDescription>(i) }) else { continue };
                if let Some(field) = collected_property(&desc, properties.as_ref()) {
                    out.push(field);
                }
            }
            out
        }
    }

    /// A folder and a file that every Windows has, for asking an app what its OK button says for each.
    fn probe_paths() -> Option<(String, String)> {
        let dir = std::path::PathBuf::from(std::env::var_os("SystemRoot").or_else(|| std::env::var_os("windir"))?);
        let file = ["win.ini", "notepad.exe", "explorer.exe"].iter().map(|n| dir.join(n)).find(|p| p.is_file())?;
        dir.is_dir().then(|| (dir.to_string_lossy().into_owned(), file.to_string_lossy().into_owned()))
    }

    impl Dialog_Impl {
        /// What the app's OK button says while a FOLDER is selected, when that is something else than for a file: such an app takes
        /// the folder as the answer (`proto::folder_label_from` says why). Asked of the app's own event sinks before the picker is
        /// shown, as Windows' dialog asks them on every change of the selection: once with a folder "selected", once with a file.
        /// Only selection changes are told, never a change of folder: after that one the JetBrains runtime takes a cancelled dialog
        /// for "use the folder that was open". Empty for a Save dialog, a folder picker, and an app that listens to nothing.
        fn folder_label(&self) -> String {
            let (sinks, before, plain_open) = {
                let st = self.st.borrow();
                (st.sinks.iter().map(|(_, s)| s.clone()).collect::<Vec<IFileDialogEvents>>(), st.ok_label.clone(), !self.save && st.options.0 & FOS_PICKFOLDERS.0 == 0)
            };
            if !plain_open || sinks.is_empty() {
                return String::new();
            }
            let Some((folder, file)) = probe_paths() else { return String::new() };
            let Ok(me) = self.to_interface::<IFileOpenDialog>().cast::<IFileDialog>() else { return String::new() };
            let ask = |path: &str| -> String {
                {
                    let mut st = self.st.borrow_mut();
                    st.probe = Some(path.to_string());
                    st.ok_label = String::new();
                }
                for s in &sinks {
                    // (what the app answers does not matter; what it calls the button while it is asked does)
                    let _ = unsafe { (Interface::vtable(s).OnSelectionChange)(Interface::as_raw(s), Interface::as_raw(&me)) };
                }
                self.st.borrow().ok_label.clone()
            };
            let for_folder = ask(&folder);
            let for_file = ask(&file);
            {
                let mut st = self.st.borrow_mut();
                st.probe = None;
                // the button is left as the app names it for a file, or as it was
                st.ok_label = if for_file.trim().is_empty() { before } else { for_file.clone() };
            }
            crate::proto::folder_label_from(&for_folder, &for_file)
        }
    }

    impl Dialog_Impl {
        /// What Windows' dialog tells the app's event sinks as it opens: the first file type
        /// (when it has a type list), the folder it is about to show, that folder change, then
        /// the (empty) selection. The request is built afterwards, so setters called in these
        /// handlers reach the picker. Returns Err when a handler closed the dialog or refused the
        /// starting folder; `closed` then says what `Show` must answer.
        fn opening_events(&self, owner: HWND, req: &mut Request) -> Result<()> {
            let sinks: Vec<IFileDialogEvents> = self.st.borrow().sinks.iter().map(|(_, s)| s.clone()).collect();
            let has_types = !self.st.borrow().filters.is_empty();
            if !sinks.is_empty()
                && let Ok(me) = self.to_interface::<IFileOpenDialog>().cast::<IFileDialog>()
            {
                if has_types {
                    for s in &sinks {
                        let _ = unsafe { (Interface::vtable(s).OnTypeChange)(Interface::as_raw(s), Interface::as_raw(&me)) };
                    }
                    if let Some(hr) = self.st.borrow().closed {
                        return Err(hr.into());
                    }
                }
                let mut denied = false;
                // (the type event may have changed the starting folder with SetFolder or
                // SetDefaultFolder; the folder event names the folder as it now stands)
                let folder = {
                    let st = self.st.borrow();
                    st.folder.clone().or_else(|| st.default_folder.clone()).or_else(|| req.folder.clone())
                };
                if let Some(folder) = folder.as_deref()
                    && let Ok(item) = item_for(folder)
                {
                    for s in &sinks {
                        let hr = unsafe {
                            (Interface::vtable(s).OnFolderChanging)(
                                Interface::as_raw(s),
                                Interface::as_raw(&me),
                                Interface::as_raw(&item),
                            )
                        };
                        if hr == S_FALSE {
                            denied = true;
                        }
                    }
                }
                if let Some(hr) = self.st.borrow().closed {
                    return Err(hr.into());
                }
                if denied {
                    crate::log("show: the app refused the starting folder (OnFolderChanging S_FALSE)");
                    self.st.borrow_mut().closed = Some(ERROR_CANCELLED.to_hresult());
                    return Err(ERROR_CANCELLED.into());
                }
                for s in &sinks {
                    let _ = unsafe { (Interface::vtable(s).OnFolderChange)(Interface::as_raw(s), Interface::as_raw(&me)) };
                }
                if let Some(hr) = self.st.borrow().closed {
                    return Err(hr.into());
                }
                for s in &sinks {
                    let _ = unsafe { (Interface::vtable(s).OnSelectionChange)(Interface::as_raw(s), Interface::as_raw(&me)) };
                }
            }
            if let Some(hr) = self.st.borrow().closed {
                return Err(hr.into());
            }
            // The opening events may have changed what the app wants (the file name, options,
            // labels, places, root, filter, type). Ask the folder-label probe after them too: its
            // answer depends on the options and the app's OK button as they now stand. The
            // picker's request is built last, so every opening-handler setter reaches it.
            let folder_label = self.folder_label();
            if !folder_label.is_empty() {
                crate::log(&format!("show: the app takes a folder too (its button says {folder_label:?} for one)"));
            }
            *req = self.request(owner);
            req.folder_label = folder_label;
            // (an opening handler, or the folder-label probe, may have called Close)
            if let Some(hr) = self.st.borrow().closed {
                return Err(hr.into());
            }
            self.st.borrow_mut().opening_events_done = true;
            Ok(())
        }

        /// Windows' dialog for this Show, on the fallback paths. If our opening events already
        /// ran, Windows' own opening round is dropped: the app must not hear it twice.
        fn real_show(&self, owner: HWND) -> Result<()> {
            let sinks = self.st.borrow().sinks.len();
            self.suppress_opening.set(if self.st.borrow().opening_events_done { sinks } else { 0 });
            let shown = unsafe { self.real.Show(Some(owner)) };
            self.suppress_opening.set(0);
            shown
        }

        /// The app's event sinks, as the app holds them.
        fn event_sinks(&self) -> Vec<IFileDialogEvents> {
            self.st.borrow().sinks.iter().map(|(_, s)| s.clone()).collect()
        }

        /// The dialog the app holds, for the events that name it.
        fn me(&self) -> Option<IFileDialog> {
            self.to_interface::<IFileOpenDialog>().cast::<IFileDialog>().ok()
        }

        /// Tells the picker what the app changed through `IFileDialogCustomize`'s setters while
        /// the dialog is open.
        fn notify(&self, update: PickUpdate) {
            if let Some(pipe) = self.st.borrow().update_pipe {
                crate::ipc::write_update(pipe, &update);
            }
        }

        fn with_control(&self, id: u32, f: impl FnOnce(&mut Control)) {
            if let Some(c) = self.st.borrow_mut().controls.iter_mut().find(|c| c.id == id) {
                f(c);
            }
        }

        /// Records a control the app added. The caller has already added it to Windows' dialog
        /// object, so the id and its kind are known good.
        fn add_control(&self, id: u32, kind: ControlKind, label: &str) {
            let control = Control { id, kind, label: label.to_string(), state: CDCS_ENABLEDVISIBLE, ..Default::default() };
            {
                let mut st = self.st.borrow_mut();
                match st.controls.iter_mut().find(|c| c.id == id) {
                    Some(c) => *c = control.clone(),
                    None => st.controls.push(control.clone()),
                }
            }
            // (an app may add controls while the dialog is open: the picker draws the new one)
            self.notify(PickUpdate::AddControl { control });
        }

        fn notify_items(&self, id: u32) {
            let items = self.st.borrow().controls.iter().find(|c| c.id == id).map(|c| c.items.clone());
            if let Some(items) = items {
                self.notify(PickUpdate::Items { id, items });
            }
        }

        /// One thing the picker reports. The real dialog object is mirrored first, so a getter the
        /// app calls in its handler answers what the user did, as with Windows' own dialog; then the
        /// app's `IFileDialogEvents` / `IFileDialogControlEvents` sinks are told, on this thread.
        fn pick_event(&self, event: PickEvent) {
            match event {
                PickEvent::Window { hwnd } => {
                    self.st.borrow_mut().picker_hwnd = Some(hwnd);
                }
                PickEvent::ButtonClicked { id } => {
                    let custom = self.to_interface::<IFileDialogCustomize>();
                    for sink in self.event_sinks() {
                        if let Ok(sink) = sink.cast::<IFileDialogControlEvents>() {
                            let _ = pass(unsafe {
                                (Interface::vtable(&sink).OnButtonClicked)(Interface::as_raw(&sink), custom.as_raw(), id)
                            });
                        }
                    }
                }
                PickEvent::CheckToggled { id, checked } => {
                    if let Ok(real) = self.real.cast::<IFileDialogCustomize>() {
                        let _ = unsafe { real.SetCheckButtonState(id, checked) };
                    }
                    self.with_control(id, |c| c.checked = checked);
                    let custom = self.to_interface::<IFileDialogCustomize>();
                    for sink in self.event_sinks() {
                        if let Ok(sink) = sink.cast::<IFileDialogControlEvents>() {
                            let _ = pass(unsafe {
                                (Interface::vtable(&sink).OnCheckButtonToggled)(
                                    Interface::as_raw(&sink),
                                    custom.as_raw(),
                                    id,
                                    WBOOL::from(checked),
                                )
                            });
                        }
                    }
                }
                PickEvent::ItemSelected { id, item } => {
                    let kind = self.st.borrow().controls.iter().find(|c| c.id == id).map(|c| c.kind);
                    // A combo box, a radio button list and an `EnableOpenDropDown` list keep a
                    // selected item (what `GetSelectedControlItem` reads). Windows' split Open /
                    // Save button reports no `OnItemSelected` for the item it runs with; a menu
                    // and the other kinds keep no selection.
                    if matches!(kind, Some(ControlKind::ComboBox | ControlKind::RadioButtonList | ControlKind::DropDown)) {
                        if let Ok(real) = self.real.cast::<IFileDialogCustomize>() {
                            let _ = unsafe { real.SetSelectedControlItem(id, item) };
                        }
                        self.with_control(id, |c| c.selected = item);
                    }
                    if kind != Some(ControlKind::DropDown) {
                        let custom = self.to_interface::<IFileDialogCustomize>();
                        for sink in self.event_sinks() {
                            if let Ok(sink) = sink.cast::<IFileDialogControlEvents>() {
                                let _ = pass(unsafe {
                                    (Interface::vtable(&sink).OnItemSelected)(Interface::as_raw(&sink), custom.as_raw(), id, item)
                                });
                            }
                        }
                    }
                }
                PickEvent::ControlActivating { id } => {
                    let custom = self.to_interface::<IFileDialogCustomize>();
                    for sink in self.event_sinks() {
                        if let Ok(sink) = sink.cast::<IFileDialogControlEvents>() {
                            let _ = pass(unsafe {
                                (Interface::vtable(&sink).OnControlActivating)(Interface::as_raw(&sink), custom.as_raw(), id)
                            });
                        }
                    }
                }
                PickEvent::EditText { id, text } => {
                    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                    if let Ok(real) = self.real.cast::<IFileDialogCustomize>() {
                        let _ = unsafe { real.SetEditBoxText(id, PCWSTR(wide.as_ptr())) };
                    }
                    self.with_control(id, |c| c.text = text);
                }
                PickEvent::FileName { name } => {
                    if let Some(live) = self.st.borrow_mut().live.as_mut() {
                        live.file_name = name;
                    }
                }
                PickEvent::SelectionChange { paths, folder, file_name } => {
                    if let Some(live) = self.st.borrow_mut().live.as_mut() {
                        live.selection = paths;
                        live.folder = folder;
                        live.file_name = file_name;
                    }
                    if let Some(me) = self.me() {
                        for sink in self.event_sinks() {
                            let _ = unsafe { (Interface::vtable(&sink).OnSelectionChange)(Interface::as_raw(&sink), Interface::as_raw(&me)) };
                        }
                    }
                }
                PickEvent::FolderChange { folder } => {
                    if let Some(live) = self.st.borrow_mut().live.as_mut() {
                        live.folder = folder;
                    }
                    if let Some(me) = self.me() {
                        for sink in self.event_sinks() {
                            let _ = unsafe { (Interface::vtable(&sink).OnFolderChange)(Interface::as_raw(&sink), Interface::as_raw(&me)) };
                        }
                    }
                }
                PickEvent::TypeChange { index } => {
                    if let Some(live) = self.st.borrow_mut().live.as_mut() {
                        live.type_index = index;
                    }
                    if let Some(me) = self.me() {
                        for sink in self.event_sinks() {
                            let _ = unsafe { (Interface::vtable(&sink).OnTypeChange)(Interface::as_raw(&sink), Interface::as_raw(&me)) };
                        }
                    }
                }
                PickEvent::FolderChanging { folder } => {
                    // Windows' dialog asks before it moves; S_FALSE from any sink keeps it where
                    // it is. The picker waits for this answer.
                    let mut allow = true;
                    if let Some(me) = self.me()
                        && let Ok(item) = item_for(&folder)
                    {
                        for sink in self.event_sinks() {
                            let hr = unsafe {
                                (Interface::vtable(&sink).OnFolderChanging)(
                                    Interface::as_raw(&sink),
                                    Interface::as_raw(&me),
                                    Interface::as_raw(&item),
                                )
                            };
                            if hr == S_FALSE {
                                allow = false;
                            }
                        }
                    }
                    crate::log(&format!("OnFolderChanging {folder:?} -> allow={allow}"));
                    self.notify(PickUpdate::FolderChangingAnswer { folder, allow });
                }
                PickEvent::OverwriteCheck { path } => {
                    let (mut accept, mut refuse) = (false, false);
                    if let Some(me) = self.me()
                        && let Ok(item) = item_for(&path)
                    {
                        for sink in self.event_sinks() {
                            let mut answer = FDE_OVERWRITE_RESPONSE::default();
                            let hr = unsafe {
                                (Interface::vtable(&sink).OnOverwrite)(
                                    Interface::as_raw(&sink),
                                    Interface::as_raw(&me),
                                    Interface::as_raw(&item),
                                    &mut answer,
                                )
                            };
                            if hr.is_ok() {
                                accept |= answer.0 == FDEOR_ACCEPT.0;
                                refuse |= answer.0 == FDEOR_REFUSE.0;
                            }
                        }
                    }
                    let answer = if accept {
                        DialogAnswer::Accept
                    } else if refuse {
                        DialogAnswer::Refuse
                    } else {
                        DialogAnswer::Default
                    };
                    crate::log(&format!("OnOverwrite {path:?} -> {answer:?}"));
                    self.notify(PickUpdate::OverwriteAnswer { path, answer });
                }
                PickEvent::FileOkCheck { path } => {
                    // The Save dialog's create question comes after OnFileOk, as in Windows'
                    // dialog: what the app reads here (`GetFileName`, `GetResults`) is the name
                    // about to be answered.
                    let name = std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let folder = std::path::Path::new(&path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
                    {
                        let mut st = self.st.borrow_mut();
                        st.file_name = name.clone();
                        if let Some(live) = st.live.as_mut() {
                            // (the getters compose the name and folder: a name the app changes
                            // later in the dialog is what a second ask sees)
                            live.selection.clear();
                            live.folder = folder.clone();
                            live.file_name = name;
                        }
                    }
                    let mut allow = true;
                    if let Some(me) = self.me() {
                        // The folder of the pick is told before `OnFileOk`, as Windows' dialog
                        // does (issue 1107). This early ask is the only `OnFileOk` the app gets
                        // when the create question follows (`show` sees `file_ok` in the answer
                        // and does not ask again), so the folder has to reach it here: the ask
                        // at the end of `show` would come after the app has already read it.
                        if !folder.is_empty()
                            && let Ok(item) = item_for(&folder)
                        {
                            for sink in self.event_sinks() {
                                let _ = unsafe {
                                    (Interface::vtable(&sink).OnFolderChanging)(
                                        Interface::as_raw(&sink),
                                        Interface::as_raw(&me),
                                        Interface::as_raw(&item),
                                    )
                                };
                            }
                        }
                        for sink in self.event_sinks() {
                            let hr = unsafe { (Interface::vtable(&sink).OnFileOk)(Interface::as_raw(&sink), Interface::as_raw(&me)) };
                            if hr == S_FALSE {
                                allow = false;
                            }
                        }
                    }
                    crate::log(&format!("OnFileOk {path:?} (before the create question) -> allow={allow}"));
                    self.notify(PickUpdate::FileOkAnswer { path, allow });
                }
                PickEvent::ShareViolationCheck { path } => {
                    let (mut accept, mut refuse) = (false, false);
                    if let Some(me) = self.me()
                        && let Ok(item) = item_for(&path)
                    {
                        for sink in self.event_sinks() {
                            let mut answer = FDE_SHAREVIOLATION_RESPONSE::default();
                            let hr = unsafe {
                                (Interface::vtable(&sink).OnShareViolation)(
                                    Interface::as_raw(&sink),
                                    Interface::as_raw(&me),
                                    Interface::as_raw(&item),
                                    &mut answer,
                                )
                            };
                            if hr.is_ok() {
                                accept |= answer.0 == FDESVR_ACCEPT.0;
                                refuse |= answer.0 == FDESVR_REFUSE.0;
                            }
                        }
                    }
                    let answer = if accept {
                        DialogAnswer::Accept
                    } else if refuse {
                        DialogAnswer::Refuse
                    } else {
                        DialogAnswer::Default
                    };
                    crate::log(&format!("OnShareViolation {path:?} -> {answer:?}"));
                    self.notify(PickUpdate::ShareViolationAnswer { path, answer });
                }
                PickEvent::FilterCheck { folder, paths } => {
                    // The app's `IShellItemFilter::IncludeItem`: S_OK shows the item, S_FALSE
                    // hides it (the picker then omits it from the listing).
                    let started = std::time::Instant::now();
                    let filter = self.st.borrow().filter.clone();
                    let mut hidden = Vec::new();
                    if let Some(filter) = filter {
                        // (the listing's folder is bound once: its children are parsed by name,
                        // not by their full paths, which took ~3 ms an item)
                        let bound = child_folder(&folder);
                        for path in &paths {
                            let item = bound.as_ref().and_then(|b| child_item(b, path)).or_else(|| item_for(path).ok());
                            if let Some(item) = item {
                                let hr = unsafe {
                                    (Interface::vtable(&filter).IncludeItem)(
                                        Interface::as_raw(&filter),
                                        Interface::as_raw(&item),
                                    )
                                };
                                if hr == S_FALSE {
                                    hidden.push(path.clone());
                                }
                            }
                        }
                    }
                    crate::log(&format!(
                        "SetFilter {folder:?}: {} of {} hidden in {:?}",
                        hidden.len(),
                        paths.len(),
                        started.elapsed()
                    ));
                    self.notify(PickUpdate::FilterAnswer { folder, hidden });
                }
            }
        }
    }

    impl IModalWindow_Impl for Dialog_Impl {
        fn Show(&self, owner: HWND) -> Result<()> {
            trace("Show");
            /// Clears the per-Show state however Show returns.
            struct Shown<'a>(&'a RefCell<State>);
            impl Drop for Shown<'_> {
                fn drop(&mut self) {
                    let mut st = self.0.borrow_mut();
                    st.showing_owner = None;
                    st.live = None;
                    st.picker_hwnd = None;
                st.opening_events_done = false;
                    st.update_pipe = None;
                }
            }
            let _shown = Shown(&self.st);
            let off = std::env::var_os("RUSTYFILES_DIALOG_OFF").is_some();
            if off {
                crate::log("show: Windows' dialog (RUSTYFILES_DIALOG_OFF)");
                return self.real_show(owner);
            }
            {
                // (a second Show on the same object starts with no answer from the first, and
                // no Close from before it)
                let mut st = self.st.borrow_mut();
                st.result = None;
                st.closed = None;
                st.probe = None;
                st.picker_hwnd = None;
            }
            let mut req = self.request(owner);
            let has_owner = !owner.is_invalid();
            {
                use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
                let mut pid = 0u32;
                unsafe { GetWindowThreadProcessId(owner, Some(&mut pid)) };
                let front = unsafe { GetForegroundWindow() } == owner;
                crate::log(&format!("show: {:?}, owner {:?} of process {pid}, owner in front: {front}", req.mode, owner.0));
            }
            if has_owner {
                unsafe {
                    let _ = EnableWindow(owner, false);
                }
            }
            // (from here until Show returns the app may ask for the dialog's window: WPF does in OnFileOk, see `IOleWindow_Impl`)
            // Set before the first opening event: a handler there may ask for the dialog's window
            // and only act when it gets one.
            {
                let mut st = self.st.borrow_mut();
                st.showing_owner = Some(owner.0 as isize);
                // Windows' dialog answers its getters with what is on screen; ours answers with what the picker shows.
                st.live = Some(Live {
                    folder: req.folder.clone().unwrap_or_default(),
                    selection: Vec::new(),
                    file_name: req.file_name.clone(),
                    type_index: req.filter_index,
                });
            }
            // Windows' dialog sends these as it opens; a picker that cannot start must fall
            // back to Windows' dialog without a second round from it. So they run only after
            // the picker's pipe is connected (`ipc::pick` calls back here). `opening_events`
            // also rebuilds the request, so every opening-handler setter reaches the picker.
            #[cfg(test)]
            let answer = {
                if self.opening_events(owner, &mut req).is_err() {
                    if has_owner {
                        unsafe {
                            let _ = EnableWindow(owner, true);
                            let _ = SetForegroundWindow(owner);
                        }
                    }
                    if let Some(hr) = self.st.borrow().closed {
                        crate::log(&format!("show: the app closed the dialog while opening ({hr:?})"));
                        return if hr == S_OK { Ok(()) } else { Err(hr.into()) };
                    }
                    return Err(ERROR_CANCELLED.into());
                }
                tests::CANNED.with(|c| c.borrow_mut().take())
            };
            #[cfg(not(test))]
            let answer = crate::ipc::pick(
                &mut req,
                owner,
                |req| self.opening_events(owner, req).is_ok(),
                |pipe| {
                    self.st.borrow_mut().update_pipe = pipe;
                    if pipe.is_some() {
                        // The request was built after the opening events; send the controls as
                        // they stand now so a setter between the two still reaches the picker.
                        let controls = self.st.borrow().controls.clone();
                        for control in controls {
                            self.notify(PickUpdate::AddControl { control });
                        }
                        if self.st.borrow().closed.is_some() {
                            self.notify(PickUpdate::Close);
                        }
                    }
                },
                |event| self.pick_event(event),
            );
            if has_owner {
                unsafe {
                    let _ = EnableWindow(owner, true);
                    let _ = SetForegroundWindow(owner);
                }
            }
            if let Some(hr) = self.st.borrow().closed {
                crate::log(&format!("show: the app closed the dialog ({hr:?})"));
                return if hr == S_OK { Ok(()) } else { Err(hr.into()) };
            }
            let Some(resp) = answer else {
                // rustyfiles couldn't help: Windows' dialog, set up as the app asked
                crate::log(&format!("show: no answer from rustyfiles ({:?}), Windows' dialog", req.mode));
                return self.real_show(owner);
            };
            if resp.windows {
                // "Use Windows' dialog for this app": this time already (later ones are not wrapped at all, see the factory)
                crate::log("show: the user chose Windows' dialog for this app");
                return self.real_show(owner);
            }
            if !resp.ok || resp.paths.is_empty() {
                crate::log("show: cancelled");
                return Err(ERROR_CANCELLED.to_hresult().into());
            }
            crate::log(&format!("show: {:?} picked {} item(s), {} event sink(s)", req.mode, resp.paths.len(), self.st.borrow().sinks.len()));
            {
                let mut st = self.st.borrow_mut();
                st.type_index = resp.filter_index.max(1);
                st.file_name = std::path::Path::new(&resp.paths[0]).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                st.result = Some(resp.paths);
                // `SetCollectedProperties`: what the user typed goes back in `GetProperties`,
                // over the values the app set.
                if !resp.collected.is_empty() {
                    let app = st.properties.take();
                    st.properties = with_collected(app.clone(), &resp.collected).or(app);
                }
            }
            // The app may still refuse the choice: only S_FALSE from OnFileOk does that (it ends
            // our dialog as cancelled). Anything else accepts, as in Windows' dialog: Chrome's
            // sinks answer E_NOTIMPL, which windows-rs would report as an error. A Save with
            // `FOS_CREATEPROMPT` already asked it before the create question, and the app said
            // yes there: asking now would be a second answer to the same click.
            let me: IFileDialog = self.to_interface::<IFileOpenDialog>().cast()?;
            let sinks: Vec<IFileDialogEvents> = self.st.borrow().sinks.iter().map(|(_, s)| s.clone()).collect();
            if !resp.file_ok {
                // The folder the pick was made in is told first, as Windows' dialog tells every folder it goes to (OnFolderChanging).
                // WHY (issue 1107, Free Download Manager: "the path in FDM still doesn't update" after 1.1.2; the reporter found it in Qt's
                // source): Qt 6's dialog keeps its `currentFolder` only from OnFolderChanging, and FDM reads that, not the selection, so
                // the old folder stayed. A folder picker's folder is the one picked; a file's is the folder it is in. What the app answers
                // does not matter here: the pick is made. (When the create question already asked `OnFileOk`, `FileOkCheck` told the folder
                // before that ask; this one would be too late to be read.)
                let picked_in = {
                    let st = self.st.borrow();
                    let first = st.result.as_ref().and_then(|r| r.first().cloned()).unwrap_or_default();
                    if req.mode == Mode::Folder { Some(first) } else { std::path::Path::new(&first).parent().map(|d| d.to_string_lossy().into_owned()) }
                };
                if let Some(dir) = picked_in.filter(|d| !d.is_empty())
                    && let Ok(item) = item_for(&dir)
                {
                    for s in &sinks {
                        let _ = unsafe { (Interface::vtable(s).OnFolderChanging)(Interface::as_raw(s), Interface::as_raw(&me), Interface::as_raw(&item)) };
                    }
                }
                for s in sinks {
                    let ok = || unsafe { (Interface::vtable(&s).OnFileOk)(Interface::as_raw(&s), Interface::as_raw(&me)) };
                    let mut hr = ok();
                    if hr == S_FALSE {
                        // a guard against a click that comes too soon (Firefox's, above) says no to a pick made within its delay: our
                        // window cannot stay open for a second try as Windows' does, so the pick is offered once more after the delay
                        std::thread::sleep(std::time::Duration::from_millis(SECOND_OFFER_MS));
                        hr = ok();
                        crate::log(&format!("show: OnFileOk said S_FALSE, offered again after {SECOND_OFFER_MS} ms: {}", if hr == S_FALSE { "refused" } else { "taken" }));
                    }
                    if hr == S_FALSE {
                        crate::log("show: the app refused the choice in OnFileOk (S_FALSE)");
                        self.st.borrow_mut().result = None;
                        return Err(ERROR_CANCELLED.to_hresult().into());
                    }
                    if hr != S_OK {
                        crate::log(&format!("show: OnFileOk answered {hr:?}, taken as accepted"));
                    }
                }
            } else {
                crate::log("show: OnFileOk was asked before the create question and accepted");
            }
            Ok(())
        }
    }

    // WHY (issue 116, Twitch Downloader, a WPF app: "File gets saved with default suggested name (not the chosen path/name) in root
    // of the app"). WPF's dialog code asks for the dialog's window in OnFileOk (`(IOleWindow)dialog`, the parent of its overwrite
    // question) before it reads the result. Our object had no IOleWindow: the cast threw, OnFileOk failed, the failure was taken as
    // "accepted" (Chrome answers E_NOTIMPL), and WPF, which had read nothing, gave the app the name the app had put in itself, with
    // no folder. Windows' dialog object has the interface. While rustyfiles is picking, the "dialog window" is the app's own window
    // that owns it; otherwise Windows' dialog answers.
    impl windows::Win32::System::Ole::IOleWindow_Impl for Dialog_Impl {
        fn GetWindow(&self) -> Result<HWND> {
            trace("GetWindow");
            if let Some(owner) = self.st.borrow().showing_owner {
                // Once the picker is up, its own window is the one the app sees; before that
                // (the opening events) the owner is the only in-process window there is.
                let h = self.st.borrow().picker_hwnd.unwrap_or(owner);
                return Ok(HWND(h as *mut c_void));
            }
            unsafe { self.real.cast::<windows::Win32::System::Ole::IOleWindow>()?.GetWindow() }
        }
        fn ContextSensitiveHelp(&self, enter: WBOOL) -> Result<()> {
            trace("ContextSensitiveHelp");
            unsafe { self.real.cast::<windows::Win32::System::Ole::IOleWindow>()?.ContextSensitiveHelp(enter.as_bool()) }
        }
    }

    // Windows' dialog object has these too; an app that asks for them gets them passed on.
    impl IFileDialog2_Impl for Dialog_Impl {
        fn SetCancelButtonLabel(&self, label: &PCWSTR) -> Result<()> {
            trace("SetCancelButtonLabel");
            let text = wstr(label);
            self.st.borrow_mut().cancel_label = text.clone();
            self.notify(PickUpdate::CancelLabel { label: text });
            unsafe { self.real.cast::<IFileDialog2>()?.SetCancelButtonLabel(*label) }
        }
        fn SetNavigationRoot(&self, psi: Ref<IShellItem>) -> Result<()> {
            trace("SetNavigationRoot");
            let i = psi.ok()?;
            // (the picker keeps navigation in this folder and below it; a non-filesystem root is
            // left to Windows' dialog, which reads it from its own state)
            let root = item_folder_name(i).unwrap_or_default();
            self.st.borrow_mut().navigation_root = root.clone();
            self.notify(PickUpdate::NavigationRoot { root });
            unsafe { self.real.cast::<IFileDialog2>()?.SetNavigationRoot(i) }
        }
    }

    // FreeCAD's Ctrl+O / Ctrl+S asks the dialog for this (see the interface); Windows' dialog has it,
    // ours answers and passes each call on (a hosted picker gets Windows' own object instead).
    impl IFileDialogPrivateW10_Impl for Dialog_Impl {
        // (a hosted picker app tells Windows' dialog to hide its own controls and draw them itself; our
        // picker has its own either way. Passed on, Windows' Enable crashes on a dialog that no picker
        // provider app hosts, so these two are answered here and not sent down.)
        unsafe fn HideControlsForHostedPickerProviderApp(&self) -> HRESULT {
            trace("HideControlsForHostedPickerProviderApp");
            S_OK
        }
        unsafe fn EnableControlsForHostedPickerProviderApp(&self) -> HRESULT {
            trace("EnableControlsForHostedPickerProviderApp");
            S_OK
        }
        unsafe fn GetPrivateOptions(&self, options: *mut u32) -> HRESULT {
            trace("GetPrivateOptions");
            if options.is_null() {
                return E_POINTER;
            }
            match self.real.cast::<IFileDialogPrivateW10>() {
                Ok(private) => unsafe { private.GetPrivateOptions(options) },
                Err(_) => {
                    // (Windows' dialog under this one predates the interface: keep the value ourselves)
                    unsafe { *options = self.st.borrow().private_options };
                    S_OK
                }
            }
        }
        unsafe fn SetPrivateOptions(&self, options: u32) -> HRESULT {
            trace("SetPrivateOptions");
            self.st.borrow_mut().private_options = options;
            match self.real.cast::<IFileDialogPrivateW10>() {
                Ok(private) => unsafe { private.SetPrivateOptions(options) },
                Err(_) => S_OK,
            }
        }
    }

    impl windows::Win32::System::Ole::IObjectWithSite_Impl for Dialog_Impl {
        fn SetSite(&self, site: Ref<IUnknown>) -> Result<()> {
            trace("SetSite");
            unsafe { self.real.cast::<windows::Win32::System::Ole::IObjectWithSite>()?.SetSite(site.as_ref()) }
        }
        fn GetSite(&self, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
            trace("GetSite");
            unsafe { (Interface::vtable(&self.real.cast::<windows::Win32::System::Ole::IObjectWithSite>()?).GetSite)(Interface::as_raw(&self.real.cast::<windows::Win32::System::Ole::IObjectWithSite>()?), iid, out).ok() }
        }
    }

    impl IFileDialog_Impl for Dialog_Impl {
        fn SetFileTypes(&self, n: u32, specs: *const COMDLG_FILTERSPEC) -> Result<()> {
            trace("SetFileTypes");
            if specs.is_null() {
                return Err(E_POINTER.into());
            }
            let specs = unsafe { std::slice::from_raw_parts(specs, n as usize) };
            unsafe { self.real.SetFileTypes(specs)? };
            let filters: Vec<Filter> =
                specs.iter().map(|s| Filter { name: wstr(&s.pszName), spec: wstr(&s.pszSpec) }).collect();
            let index = self.st.borrow().type_index.max(1);
            self.st.borrow_mut().filters = filters.clone();
            self.notify(PickUpdate::FileTypes { filters, index });
            Ok(())
        }
        fn SetFileTypeIndex(&self, i: u32) -> Result<()> {
            trace("SetFileTypeIndex");
            unsafe { self.real.SetFileTypeIndex(i)? };
            {
                let mut st = self.st.borrow_mut();
                st.type_index = i;
                if let Some(live) = st.live.as_mut() {
                    live.type_index = i;
                }
            }
            self.notify(PickUpdate::FileTypeIndex { index: i });
            Ok(())
        }
        fn GetFileTypeIndex(&self) -> Result<u32> {
            trace("GetFileTypeIndex");
            if self.st.borrow().result.is_some() {
                return Ok(self.st.borrow().type_index);
            }
            if let Some(index) = self.st.borrow().live.as_ref().map(|l| l.type_index).filter(|i| *i > 0) {
                return Ok(index);
            }
            unsafe { self.real.GetFileTypeIndex() }
        }
        fn Advise(&self, sink: Ref<IFileDialogEvents>) -> Result<u32> {
            trace("Advise");
            let s = sink.ok()?;
            // Windows' dialog is given a relay: what it tells the sink names THIS object, the one the app holds (see `Relay`)
            let me = self.to_interface::<IFileOpenDialog>().cast::<IFileDialog>()?;
            let me_custom = self.to_interface::<IFileDialogCustomize>();
            let relay: IFileDialogEvents =
                Relay { app: s.clone(), me: me.as_raw(), me_custom: me_custom.as_raw(), suppress: self.suppress_opening.clone() }.into();
            let cookie = unsafe { self.real.Advise(&relay)? };
            self.st.borrow_mut().sinks.push((cookie, s.clone()));
            Ok(cookie)
        }
        fn Unadvise(&self, cookie: u32) -> Result<()> {
            trace("Unadvise");
            self.st.borrow_mut().sinks.retain(|(c, _)| *c != cookie);
            unsafe { self.real.Unadvise(cookie) }
        }
        fn SetOptions(&self, fos: FILEOPENDIALOGOPTIONS) -> Result<()> {
            trace("SetOptions");
            // Windows' dialog refuses this once Show has started (measured: E_UNEXPECTED). The
            // real object here has never been shown, so it would accept it; say what Windows says.
            if self.st.borrow().live.is_some() {
                return Err(E_UNEXPECTED.into());
            }
            unsafe { self.real.SetOptions(fos)? };
            self.st.borrow_mut().options = fos;
            self.notify(PickUpdate::Options { options: fos.0 as u32 });
            Ok(())
        }
        fn GetOptions(&self) -> Result<FILEOPENDIALOGOPTIONS> {
            trace("GetOptions");
            unsafe { self.real.GetOptions() }
        }
        fn SetDefaultFolder(&self, psi: Ref<IShellItem>) -> Result<()> {
            trace("SetDefaultFolder");
            let i = psi.ok()?;
            unsafe { self.real.SetDefaultFolder(i)? };
            // Windows' dialog accepts this while open but keeps showing the same folder; it is
            // for the next Show. Do not change `live`, the getters still answer the open folder.
            self.st.borrow_mut().default_folder = item_folder_name(i);
            Ok(())
        }
        fn SetFolder(&self, psi: Ref<IShellItem>) -> Result<()> {
            trace("SetFolder");
            let i = psi.ok()?;
            unsafe { self.real.SetFolder(i)? };
            // Windows' dialog accepts this while open but does not change the folder on screen
            // (measured: S_OK, GetFolder still the open folder). Keep it for the next Show only.
            self.st.borrow_mut().folder = item_folder_name(i);
            Ok(())
        }
        fn GetFolder(&self) -> Result<IShellItem> {
            trace("GetFolder");
            if let Some(first) = self.first_picked() {
                crate::log("GetFolder");
                if let Some(dir) = std::path::Path::new(&first).parent() {
                    return item_for(&dir.to_string_lossy());
                }
            }
            if let Some(folder) = self.st.borrow().live.as_ref().map(|l| l.folder.clone()).filter(|f| !f.is_empty()) {
                return item_for(&folder);
            }
            unsafe { self.real.GetFolder() }
        }
        fn GetCurrentSelection(&self) -> Result<IShellItem> {
            trace("GetCurrentSelection");
            // (while the app is asked what it does with a selection: that selection)
            let probe = self.st.borrow().probe.clone();
            if let Some(p) = probe {
                return item_for(&p);
            }
            if let Some(first) = self.first_picked() {
                return item_for(&first);
            }
            if let Some(first) = self.st.borrow().live.as_ref().and_then(|l| l.selection.first().cloned()) {
                return item_for(&first);
            }
            unsafe { self.real.GetCurrentSelection() }
        }
        fn SetFileName(&self, name: &PCWSTR) -> Result<()> {
            trace("SetFileName");
            unsafe { self.real.SetFileName(*name)? };
            let text = wstr(name);
            {
                let mut st = self.st.borrow_mut();
                st.file_name = text.clone();
                if let Some(live) = st.live.as_mut() {
                    live.file_name = text.clone();
                }
            }
            self.notify(PickUpdate::FileName { name: text });
            Ok(())
        }
        fn GetFileName(&self) -> Result<PWSTR> {
            trace("GetFileName");
            if self.st.borrow().probe.is_some() {
                return co_string(&self.st.borrow().file_name);
            }
            if let Some(first) = self
                .st
                .borrow()
                .result
                .as_ref()
                .and_then(|r| r.first().cloned())
            {
                crate::log("GetFileName");
                // A file-system path names the file exactly (with the extension the shell's
                // display name may hide). A shell item's parsing name may end in an internal
                // `{GUID}`, so ask the item for its displayed name.
                if !std::path::Path::new(&first).is_absolute()
                    && let Ok(item) = item_for(&first)
                    && let Ok(p) = unsafe { item.GetDisplayName(SIGDN_NORMALDISPLAY) }
                {
                    let name = unsafe { p.to_string() }.unwrap_or_default();
                    unsafe { CoTaskMemFree(Some(p.0 as *const c_void)) };
                    if !name.is_empty() {
                        return co_string(&name);
                    }
                }
                return co_string(&self.st.borrow().file_name);
            }
            if let Some(name) = self.st.borrow().live.as_ref().map(|l| l.file_name.clone()) {
                return co_string(&name);
            }
            unsafe { self.real.GetFileName() }
        }
        fn SetTitle(&self, title: &PCWSTR) -> Result<()> {
            trace("SetTitle");
            unsafe { self.real.SetTitle(*title)? };
            let text = wstr(title);
            self.st.borrow_mut().title = text.clone();
            self.notify(PickUpdate::Title { title: text });
            Ok(())
        }
        fn SetOkButtonLabel(&self, text: &PCWSTR) -> Result<()> {
            trace("SetOkButtonLabel");
            unsafe { self.real.SetOkButtonLabel(*text)? };
            let label = wstr(text);
            self.st.borrow_mut().ok_label = label.clone();
            self.notify(PickUpdate::OkLabel { label });
            Ok(())
        }
        fn SetFileNameLabel(&self, label: &PCWSTR) -> Result<()> {
            trace("SetFileNameLabel");
            let text = wstr(label);
            self.st.borrow_mut().file_name_label = text.clone();
            self.notify(PickUpdate::FileNameLabel { label: text });
            unsafe { self.real.SetFileNameLabel(*label) }
        }
        fn GetResult(&self) -> Result<IShellItem> {
            trace("GetResult");
            let live = self.st.borrow().live.as_ref().and_then(|l| {
                l.selection.first().cloned().or_else(|| {
                    (!l.folder.is_empty() && !l.file_name.is_empty())
                        .then(|| std::path::Path::new(&l.folder).join(&l.file_name).to_string_lossy().into_owned())
                })
            });
            let first = self.st.borrow().result.as_ref().and_then(|r| r.first().cloned()).or(live);
            if let Some(first) = first {
                let r = item_for(&first);
                // whether the app gets a file system item (what print drivers check)
                let fs = r.as_ref().ok().and_then(|i| unsafe { i.GetAttributes(windows::Win32::System::SystemServices::SFGAO_FILESYSTEM) }.ok()).is_some_and(|a| a.0 & windows::Win32::System::SystemServices::SFGAO_FILESYSTEM.0 != 0);
                crate::log(&format!("GetResult -> {}, file system item: {fs}", if r.is_ok() { "ok" } else { "FAILED" }));
                return r;
            }
            unsafe { self.real.GetResult() }
        }
        fn AddPlace(&self, psi: Ref<IShellItem>, fdap: FDAP) -> Result<()> {
            trace("AddPlace");
            let i = psi.ok()?;
            // The picker's navigation pane shows the places it can open (folders); Windows' own
            // dialog still gets every one of them, whatever it is.
            if let Some(path) = item_path(i) {
                let name = item_name(i);
                let name = if name.is_empty() {
                    std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.clone())
                } else {
                    name
                };
                let place = Place { name, path, bottom: fdap == FDAP_BOTTOM };
                {
                    let mut st = self.st.borrow_mut();
                    st.places.push(place);
                }
                let places = self.st.borrow().places.clone();
                self.notify(PickUpdate::Places { places });
            } else {
                crate::log("AddPlace: not a folder the picker can open; Windows' dialog keeps it");
            }
            unsafe { self.real.AddPlace(i, fdap) }
        }
        fn SetDefaultExtension(&self, ext: &PCWSTR) -> Result<()> {
            trace("SetDefaultExtension");
            unsafe { self.real.SetDefaultExtension(*ext)? };
            let ext = wstr(ext);
            self.st.borrow_mut().default_ext = ext.clone();
            self.notify(PickUpdate::DefaultExtension { ext });
            Ok(())
        }
        fn Close(&self, hr: HRESULT) -> Result<()> {
            trace("Close");
            // Windows' Close ends Show with this HRESULT. While rustyfiles is picking, the
            // picker is told to close as cancelled; Show returns the stored HRESULT.
            self.st.borrow_mut().closed = Some(hr);
            self.notify(PickUpdate::Close);
            unsafe { self.real.Close(hr) }
        }
        fn SetClientGuid(&self, guid: *const GUID) -> Result<()> {
            trace("SetClientGuid");
            if guid.is_null() {
                return Err(E_POINTER.into());
            }
            let g = unsafe { &*guid };
            self.st.borrow_mut().client_guid = guid_key(g);
            unsafe { self.real.SetClientGuid(guid) }
        }
        fn ClearClientData(&self) -> Result<()> {
            trace("ClearClientData");
            // (the picker keeps the dialog's last folder; this forgets it, as Windows forgets
            // the state it caches for the dialog)
            self.st.borrow_mut().clear_client_data = true;
            unsafe { self.real.ClearClientData() }
        }
        fn SetFilter(&self, filter: Ref<IShellItemFilter>) -> Result<()> {
            trace("SetFilter");
            let filter = filter.ok()?.clone();
            self.st.borrow_mut().filter = Some(filter.clone());
            // set while the dialog is open: the listing on screen has to be filtered now, not
            // only from the next folder
            self.notify(PickUpdate::FilterSet);
            unsafe { self.real.SetFilter(&filter) }
        }
    }

    impl IFileOpenDialog_Impl for Dialog_Impl {
        fn GetResults(&self) -> Result<IShellItemArray> {
            trace("GetResults");
            if let Some(r) = self.picked() {
                let a = items_for(&r);
                crate::log(&format!("GetResults -> {}", if a.is_ok() { "ok" } else { "FAILED" }));
                return a;
            }
            if let Some(selection) = self.st.borrow().live.as_ref().map(|l| l.selection.clone()).filter(|s| !s.is_empty()) {
                return items_for(&selection);
            }
            // (while rustyfiles is showing it: no selection is an empty list, not an error, as
            // Windows' dialog answers at the opening OnSelectionChange)
            if self.st.borrow().live.is_some() {
                return items_for(&[]);
            }
            unsafe { self.real.cast::<IFileOpenDialog>()?.GetResults() }
        }
        fn GetSelectedItems(&self) -> Result<IShellItemArray> {
            trace("GetSelectedItems");
            if let Some(r) = self.picked() {
                return items_for(&r);
            }
            if let Some(selection) = self.st.borrow().live.as_ref().map(|l| l.selection.clone()).filter(|s| !s.is_empty()) {
                return items_for(&selection);
            }
            if self.st.borrow().live.is_some() {
                return items_for(&[]);
            }
            unsafe { self.real.cast::<IFileOpenDialog>()?.GetSelectedItems() }
        }
    }

    impl IFileSaveDialog_Impl for Dialog_Impl {
        fn SetSaveAsItem(&self, psi: Ref<IShellItem>) -> Result<()> {
            trace("SetSaveAsItem");
            let i = psi.ok()?;
            // Windows' Save dialog refuses this once Show has started (measured: E_UNEXPECTED).
            if self.st.borrow().live.is_some() {
                return Err(E_UNEXPECTED.into());
            }
            unsafe { self.real.cast::<IFileSaveDialog>()?.SetSaveAsItem(i)? };
            if let Some(p) = item_path(i) {
                let path = std::path::Path::new(&p);
                let folder = path.parent().map(|d| d.to_string_lossy().into_owned());
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let mut st = self.st.borrow_mut();
                st.folder = folder;
                st.file_name = name;
            }
            Ok(())
        }
        fn SetProperties(&self, store: Ref<IPropertyStore>) -> Result<()> {
            trace("SetProperties");
            let s = store.ok()?;
            unsafe { self.real.cast::<IFileSaveDialog>()?.SetProperties(s)? };
            self.st.borrow_mut().properties = Some(s.clone());
            Ok(())
        }
        fn SetCollectedProperties(&self, list: Ref<IPropertyDescriptionList>, append_default: WBOOL) -> Result<()> {
            trace("SetCollectedProperties");
            let list = list.ok()?;
            unsafe { self.real.cast::<IFileSaveDialog>()?.SetCollectedProperties(list, append_default.as_bool())? };
            self.st.borrow_mut().collected = Some((*list).clone());
            Ok(())
        }
        fn GetProperties(&self) -> Result<IPropertyStore> {
            trace("GetProperties");
            // Picked in rustyfiles: the real dialog was never shown and has none to give (it
            // fails, and "Microsoft Print to PDF", which asks for them, then gave up on the file
            // and fell back to its "Print to file" prompt). The app's own properties, else an
            // empty store: nothing was edited.
            if self.st.borrow().result.is_some() {
                if let Some(s) = self.st.borrow().properties.clone() {
                    return Ok(s);
                }
                let mut p: *mut c_void = std::ptr::null_mut();
                unsafe { windows::Win32::UI::Shell::PropertiesSystem::PSCreateMemoryPropertyStore(&IPropertyStore::IID, &mut p)? };
                return Ok(unsafe { IPropertyStore::from_raw(p) });
            }
            unsafe { self.real.cast::<IFileSaveDialog>()?.GetProperties() }
        }
        fn ApplyProperties(&self, psi: Ref<IShellItem>, store: Ref<IPropertyStore>, hwnd: HWND, sink: Ref<IFileOperationProgressSink>) -> Result<()> {
            trace("ApplyProperties");
            let item = psi.ok()?;
            let properties = store.ok()?;
            // Picked in rustyfiles: Windows' dialog was never shown, and its ApplyProperties
            // answers S_OK but writes nothing to the item. The app's properties are applied to
            // the item here instead (the same property store, on the same file).
            if self.st.borrow().result.is_some() {
                return apply_properties(&item, &properties);
            }
            unsafe { self.real.cast::<IFileSaveDialog>()?.ApplyProperties(item, properties, hwnd, sink.as_ref()) }
        }
    }

    /// What Windows' dialog tells the app's event sink, passed on with the dialog the app holds (this wrapper) in place of Windows' own
    /// object. An app that keeps its state per dialog (or compares the dialog it is told about with its own) did not recognise
    /// Windows' object: issue 163, SolidWorks' "Save as PDF" (its own controls, so Windows' dialog was shown) failed with rustyfiles
    /// installed. The custom controls' events (`IFileDialogControlEvents`) go the same way when the app's sink takes them.
    ///
    /// `me` and `me_custom` are not counted references: the wrapper owns Windows' dialog, which owns this relay, so the wrapper outlives
    /// every call made here (a counted one would keep the three alive for ever).
    #[implement(IFileDialogEvents, IFileDialogControlEvents)]
    struct Relay {
        app: IFileDialogEvents,
        me: *mut c_void,
        me_custom: *mut c_void,
        /// Nonzero until this many sinks saw the suppressed opening `OnSelectionChange`.
        suppress: Rc<Cell<usize>>,
    }

    /// An HRESULT as the `Result` of an implemented method, keeping a success code other than S_OK (an OnFileOk's S_FALSE refuses the
    /// file).
    fn pass(hr: HRESULT) -> Result<()> {
        if hr == S_OK { Ok(()) } else { Err(windows::core::Error::from_hresult(hr)) }
    }

    impl IFileDialogEvents_Impl for Relay_Impl {
        fn OnFileOk(&self, _: Ref<IFileDialog>) -> Result<()> {
            pass(unsafe { (Interface::vtable(&self.app).OnFileOk)(Interface::as_raw(&self.app), self.me) })
        }
        fn OnFolderChanging(&self, _: Ref<IFileDialog>, folder: Ref<IShellItem>) -> Result<()> {
            if self.suppress.get() > 0 {
                return Ok(());
            }
            let f = folder.as_ref().map_or(std::ptr::null_mut(), Interface::as_raw);
            pass(unsafe { (Interface::vtable(&self.app).OnFolderChanging)(Interface::as_raw(&self.app), self.me, f) })
        }
        fn OnFolderChange(&self, _: Ref<IFileDialog>) -> Result<()> {
            if self.suppress.get() > 0 {
                return Ok(());
            }
            pass(unsafe { (Interface::vtable(&self.app).OnFolderChange)(Interface::as_raw(&self.app), self.me) })
        }
        fn OnSelectionChange(&self, _: Ref<IFileDialog>) -> Result<()> {
            if self.suppress.get() > 0 {
                self.suppress.set(self.suppress.get() - 1);
                return Ok(());
            }
            pass(unsafe { (Interface::vtable(&self.app).OnSelectionChange)(Interface::as_raw(&self.app), self.me) })
        }
        fn OnShareViolation(&self, _: Ref<IFileDialog>, item: Ref<IShellItem>) -> Result<FDE_SHAREVIOLATION_RESPONSE> {
            let i = item.as_ref().map_or(std::ptr::null_mut(), Interface::as_raw);
            let mut r = FDE_SHAREVIOLATION_RESPONSE::default();
            pass(unsafe { (Interface::vtable(&self.app).OnShareViolation)(Interface::as_raw(&self.app), self.me, i, &mut r) }).map(|_| r)
        }
        fn OnTypeChange(&self, _: Ref<IFileDialog>) -> Result<()> {
            if self.suppress.get() > 0 {
                return Ok(());
            }
            pass(unsafe { (Interface::vtable(&self.app).OnTypeChange)(Interface::as_raw(&self.app), self.me) })
        }
        fn OnOverwrite(&self, _: Ref<IFileDialog>, item: Ref<IShellItem>) -> Result<FDE_OVERWRITE_RESPONSE> {
            let i = item.as_ref().map_or(std::ptr::null_mut(), Interface::as_raw);
            let mut r = FDE_OVERWRITE_RESPONSE::default();
            pass(unsafe { (Interface::vtable(&self.app).OnOverwrite)(Interface::as_raw(&self.app), self.me, i, &mut r) }).map(|_| r)
        }
    }

    impl IFileDialogControlEvents_Impl for Relay_Impl {
        fn OnItemSelected(&self, _: Ref<IFileDialogCustomize>, id: u32, item: u32) -> Result<()> {
            let c: IFileDialogControlEvents = self.app.cast().map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_NOTIMPL))?;
            pass(unsafe { (Interface::vtable(&c).OnItemSelected)(Interface::as_raw(&c), self.me_custom, id, item) })
        }
        fn OnButtonClicked(&self, _: Ref<IFileDialogCustomize>, id: u32) -> Result<()> {
            let c: IFileDialogControlEvents = self.app.cast().map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_NOTIMPL))?;
            pass(unsafe { (Interface::vtable(&c).OnButtonClicked)(Interface::as_raw(&c), self.me_custom, id) })
        }
        fn OnCheckButtonToggled(&self, _: Ref<IFileDialogCustomize>, id: u32, checked: WBOOL) -> Result<()> {
            let c: IFileDialogControlEvents = self.app.cast().map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_NOTIMPL))?;
            pass(unsafe { (Interface::vtable(&c).OnCheckButtonToggled)(Interface::as_raw(&c), self.me_custom, id, checked) })
        }
        fn OnControlActivating(&self, _: Ref<IFileDialogCustomize>, id: u32) -> Result<()> {
            let c: IFileDialogControlEvents = self.app.cast().map_err(|_| windows::core::Error::from(windows::Win32::Foundation::E_NOTIMPL))?;
            pass(unsafe { (Interface::vtable(&c).OnControlActivating)(Interface::as_raw(&c), self.me_custom, id) })
        }
    }

    impl IFileDialogCustomize_Impl for Dialog_Impl {
        fn EnableOpenDropDown(&self, id: u32) -> Result<()> {
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.EnableOpenDropDown(id)? };
            // (it makes this id the Open / Save button's split item list: keep the items; the
            // picker draws it as the button, not as a field of its own)
            let control = {
                let mut st = self.st.borrow_mut();
                let control = match st.controls.iter_mut().find(|c| c.id == id) {
                    Some(c) => {
                        c.kind = ControlKind::DropDown;
                        c.clone()
                    }
                    None => {
                        let control = Control {
                            id,
                            kind: ControlKind::DropDown,
                            state: CDCS_ENABLEDVISIBLE,
                            ..Default::default()
                        };
                        st.controls.push(control.clone());
                        control
                    }
                };
                control
            };
            self.notify(PickUpdate::AddControl { control });
            Ok(())
        }
        fn AddMenu(&self, id: u32, label: &PCWSTR) -> Result<()> {
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.AddMenu(id, *label)? };
            self.add_control(id, ControlKind::Menu, &wstr(label));
            Ok(())
        }
        fn AddPushButton(&self, id: u32, label: &PCWSTR) -> Result<()> {
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.AddPushButton(id, *label)? };
            self.add_control(id, ControlKind::PushButton, &wstr(label));
            Ok(())
        }
        fn AddComboBox(&self, id: u32) -> Result<()> {
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.AddComboBox(id)? };
            self.add_control(id, ControlKind::ComboBox, "");
            Ok(())
        }
        fn AddRadioButtonList(&self, id: u32) -> Result<()> {
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.AddRadioButtonList(id)? };
            self.add_control(id, ControlKind::RadioButtonList, "");
            Ok(())
        }
        fn AddCheckButton(&self, id: u32, label: &PCWSTR, checked: WBOOL) -> Result<()> {
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.AddCheckButton(id, *label, checked.as_bool())? };
            self.add_control(id, ControlKind::CheckButton, &wstr(label));
            self.with_control(id, |c| c.checked = checked.as_bool());
            // (`AddControl` went out before the initial state: tell the picker at once)
            self.notify(PickUpdate::Checked { id, checked: checked.as_bool() });
            Ok(())
        }
        fn AddEditBox(&self, id: u32, text: &PCWSTR) -> Result<()> {
            let text = wstr(text);
            let c: IFileDialogCustomize = self.real.cast()?;
            let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe { c.AddEditBox(id, PCWSTR(wide.as_ptr()))? };
            self.add_control(id, ControlKind::EditBox, "");
            self.with_control(id, |c| c.text = text.clone());
            // (`AddControl` went out before the initial text: tell the picker at once)
            self.notify(PickUpdate::Text { id, text: text.clone() });
            Ok(())
        }
        fn AddSeparator(&self, id: u32) -> Result<()> {
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.AddSeparator(id)? };
            self.add_control(id, ControlKind::Separator, "");
            Ok(())
        }
        fn AddText(&self, id: u32, text: &PCWSTR) -> Result<()> {
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.AddText(id, *text)? };
            self.add_control(id, ControlKind::Text, &wstr(text));
            Ok(())
        }
        fn SetControlLabel(&self, id: u32, label: &PCWSTR) -> Result<()> {
            let text = wstr(label);
            let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.SetControlLabel(id, PCWSTR(wide.as_ptr()))? };
            self.with_control(id, |c| c.label = text.clone());
            self.notify(PickUpdate::ControlLabel { id, label: text });
            Ok(())
        }
        fn GetControlState(&self, id: u32) -> Result<CDCONTROLSTATEF> {
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.GetControlState(id) }
        }
        fn SetControlState(&self, id: u32, state: CDCONTROLSTATEF) -> Result<()> {
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.SetControlState(id, state)? };
            self.with_control(id, |c| c.state = state.0 as u32);
            self.notify(PickUpdate::ControlState { id, state: state.0 as u32 });
            Ok(())
        }
        fn GetEditBoxText(&self, id: u32) -> Result<*mut u16> {
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.GetEditBoxText(id) }
        }
        fn SetEditBoxText(&self, id: u32, text: &PCWSTR) -> Result<()> {
            let value = wstr(text);
            let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.SetEditBoxText(id, PCWSTR(wide.as_ptr()))? };
            self.with_control(id, |c| c.text = value.clone());
            self.notify(PickUpdate::Text { id, text: value });
            Ok(())
        }
        fn GetCheckButtonState(&self, id: u32) -> Result<WBOOL> {
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.GetCheckButtonState(id) }
        }
        fn SetCheckButtonState(&self, id: u32, checked: WBOOL) -> Result<()> {
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.SetCheckButtonState(id, checked.as_bool())? };
            self.with_control(id, |c| c.checked = checked.as_bool());
            self.notify(PickUpdate::Checked { id, checked: checked.as_bool() });
            Ok(())
        }
        fn AddControlItem(&self, id: u32, item: u32, label: &PCWSTR) -> Result<()> {
            let text = wstr(label);
            let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.AddControlItem(id, item, PCWSTR(wide.as_ptr()))? };
            self.with_control(id, |c| c.items.push(ControlItem { id: item, label: text, state: CDCS_ENABLEDVISIBLE }));
            self.notify_items(id);
            Ok(())
        }
        fn RemoveControlItem(&self, id: u32, item: u32) -> Result<()> {
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.RemoveControlItem(id, item)? };
            self.with_control(id, |c| c.items.retain(|i| i.id != item));
            self.notify_items(id);
            Ok(())
        }
        fn RemoveAllControlItems(&self, id: u32) -> Result<()> {
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.RemoveAllControlItems(id)? };
            self.with_control(id, |c| c.items.clear());
            self.notify_items(id);
            Ok(())
        }
        fn GetControlItemState(&self, id: u32, item: u32) -> Result<CDCONTROLSTATEF> {
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.GetControlItemState(id, item) }
        }
        fn SetControlItemState(&self, id: u32, item: u32, state: CDCONTROLSTATEF) -> Result<()> {
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.SetControlItemState(id, item, state)? };
            self.with_control(id, |c| {
                if let Some(i) = c.items.iter_mut().find(|i| i.id == item) {
                    i.state = state.0 as u32;
                }
            });
            self.notify(PickUpdate::ItemState { id, item, state: state.0 as u32 });
            Ok(())
        }
        fn GetSelectedControlItem(&self, id: u32) -> Result<u32> {
            // (`EnableOpenDropDown` items belong to the Open / Save button; the native dialog
            // keeps no readable selection for them there, so the wrapper's own state answers)
            if let Some(c) = self.st.borrow().controls.iter().find(|c| c.id == id && c.kind == ControlKind::DropDown) {
                return Ok(c.selected);
            }
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.GetSelectedControlItem(id) }
        }
        fn SetSelectedControlItem(&self, id: u32, item: u32) -> Result<()> {
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.SetSelectedControlItem(id, item)? };
            self.with_control(id, |c| c.selected = item);
            self.notify(PickUpdate::Selected { id, item });
            Ok(())
        }
        fn StartVisualGroup(&self, id: u32, label: &PCWSTR) -> Result<()> {
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.StartVisualGroup(id, *label)? };
            self.add_control(id, ControlKind::GroupStart, &wstr(label));
            Ok(())
        }
        fn EndVisualGroup(&self) -> Result<()> {
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.EndVisualGroup()? };
            let end = Control { kind: ControlKind::GroupEnd, ..Default::default() };
            self.st.borrow_mut().controls.push(end.clone());
            self.notify(PickUpdate::AddControl { control: end });
            Ok(())
        }
        fn MakeProminent(&self, id: u32) -> Result<()> {
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.MakeProminent(id)? };
            self.with_control(id, |c| c.prominent = true);
            self.notify(PickUpdate::Prominent { id });
            Ok(())
        }
        fn SetControlItemText(&self, id: u32, item: u32, label: &PCWSTR) -> Result<()> {
            let text = wstr(label);
            let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let c: IFileDialogCustomize = self.real.cast()?;
            unsafe { c.SetControlItemText(id, item, PCWSTR(wide.as_ptr()))? };
            self.with_control(id, |c| {
                if let Some(i) = c.items.iter_mut().find(|i| i.id == item) {
                    i.label = text.clone();
                }
            });
            self.notify(PickUpdate::ItemText { id, item, label: text });
            Ok(())
        }
    }

    #[cfg(test)]
    pub(super) mod tests {
        use super::*;
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};

        /// Issue 589: as Windows' dialog does, ours says no to IInspectable, IAgileObject and IMarshal from each of its
        /// interfaces, and still works.
        #[test]
        fn a_dialog_is_no_winrt_or_agile_object_as_windows_own_is_not() {
            const NO: [GUID; 3] = [
                windows::core::IInspectable::IID,
                GUID::from_u128(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90), // IAgileObject
                GUID::from_u128(0x00000003_0000_0000_c000_000000000046), // IMarshal
            ];
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                for save in [false, true] {
                    let unk = make(save).unwrap();
                    let froms: [IUnknown; 4] = [
                        unk.clone(),
                        unk.cast::<IFileDialog>().unwrap().cast().unwrap(),
                        unk.cast::<IFileDialogCustomize>().unwrap().into(),
                        unk.cast::<IOleWindow>().unwrap().into(),
                    ];
                    for from in &froms {
                        for iid in NO {
                            let mut p = std::ptr::null_mut();
                            assert_eq!(from.query(&iid, &mut p), E_NOINTERFACE, "{iid:?}");
                            assert!(p.is_null());
                        }
                    }
                    let custom: IFileDialogCustomize = unk.cast().unwrap();
                    assert_eq!(custom.cast::<IUnknown>().unwrap(), unk, "one identity");
                    let dialog: IFileDialog = custom.cast().unwrap();
                    dialog.SetTitle(w!("rf-dialog test")).unwrap();
                    dialog.SetOptions(FOS_NOCHANGEDIR).unwrap();
                    assert!(dialog.GetOptions().unwrap().contains(FOS_NOCHANGEDIR));
                    assert!(dialog.cast::<IFileSaveDialog>().is_ok());
                }
            }
        }

        /// Issue 1107: the items of a pick are real file system items, a folder as a folder and a file being saved too, as Qt's
        /// dialog code asks before it reads their paths.
        #[test]
        fn picked_items_are_file_system_items() {
            use windows::Win32::System::SystemServices::{SFGAO_FILESYSTEM, SFGAO_FOLDER};
            // (the temp folder by its long name: on a machine whose profile folder has a short alias, as GitHub's runners do
            // (`RUNNER~1`), the shell item gives the path back long; as in issue 186)
            let temp = std::env::temp_dir();
            let temp = temp.canonicalize().map(|p| std::path::PathBuf::from(p.to_string_lossy().trim_start_matches(r"\\?\"))).unwrap_or(temp);
            let dir = temp.join(format!("rf-dialog-items-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let not_yet = dir.join("new file.txt");
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                let paths = vec![dir.to_string_lossy().into_owned(), not_yet.to_string_lossy().into_owned()];
                let arr = items_for(&paths).unwrap();
                assert_eq!(arr.GetCount().unwrap(), 2);
                let folder = arr.GetItemAt(0).unwrap();
                let attrs = folder.GetAttributes(SFGAO_FILESYSTEM | SFGAO_FOLDER).unwrap();
                assert!(attrs.contains(SFGAO_FILESYSTEM) && attrs.contains(SFGAO_FOLDER), "{attrs:?}");
                assert_eq!(item_path(&folder).map(std::path::PathBuf::from), Some(dir.clone()));
                let file = arr.GetItemAt(1).unwrap();
                assert!(file.GetAttributes(SFGAO_FILESYSTEM).unwrap().contains(SFGAO_FILESYSTEM));
                assert_eq!(item_path(&file).map(std::path::PathBuf::from), Some(not_yet));
            }
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// Issue 977: the shell's own processes are left to Windows' dialog, whatever the case of the name; other apps are not.
        #[test]
        fn the_shell_gets_windows_own_class() {
            for exe in ["explorer.exe", "EXPLORER.EXE", "sihost.exe", "StartMenuExperienceHost.exe", "SearchHost.exe"] {
                assert!(is_shell(exe), "{exe}");
            }
            for exe in ["notepad.exe", "chrome.exe", "WhatsApp.Root.exe", "rustyfiles.exe", "explorer.exe.bak", ""] {
                assert!(!is_shell(exe), "{exe}");
            }
        }

        /// Issue 625: with a DLP agent's hook module in the app, the app gets Windows' class factory itself.
        #[test]
        fn a_process_with_a_hook_module_gets_windows_own_class() {
            use std::os::windows::ffi::OsStrExt;
            assert_eq!(hooked_by(), None);
            let dir = std::env::temp_dir().join(format!("rf-dialog-hook-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let fake = dir.join("SecurityEv.dll");
            // (any DLL a test has no other use for, under the agent's name)
            std::fs::copy(r"C:\Windows\System32\mscms.dll", &fake).unwrap();
            let wide: Vec<u16> = fake.as_os_str().encode_wide().chain([0]).collect();
            let lib = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) }.expect("the copy loads");
            assert_eq!(hooked_by().as_deref(), Some("SecurityEv.dll"));
            let mut out: *mut c_void = std::ptr::null_mut();
            let hr = unsafe { DllGetClassObject(&FileOpenDialog, &IClassFactory::IID, &mut out) };
            assert_eq!(hr, S_OK);
            let factory = unsafe { IClassFactory::from_raw(out) };
            // comdlg32's own factory: its code is in comdlg32.dll, not in this module
            let vtable = unsafe { *(out as *const *const c_void) };
            let mut module = windows::Win32::Foundation::HMODULE::default();
            unsafe {
                windows::Win32::System::LibraryLoader::GetModuleHandleExW(
                    windows::Win32::System::LibraryLoader::GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                        | windows::Win32::System::LibraryLoader::GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                    PCWSTR(vtable as *const u16),
                    &mut module,
                )
                .unwrap();
                assert_eq!(module, GetModuleHandleW(w!("comdlg32.dll")).unwrap(), "Windows' factory");
            }
            drop(factory);
            unsafe { windows::Win32::Foundation::FreeLibrary(lib).unwrap() };
            assert_eq!(hooked_by(), None);
            let _ = std::fs::remove_dir_all(&dir);
        }

        thread_local! {
            /// What "rustyfiles" answers the next Show with.
            pub static CANNED: RefCell<Option<crate::proto::Response>> = const { RefCell::new(None) };
        }

        /// An app's event sink that does in OnFileOk what WPF's dialog code does: it asks for the dialog's window first, then reads
        /// the result.
        #[implement(IFileDialogEvents)]
        struct WpfLike {
            got: std::rc::Rc<RefCell<Option<(isize, String)>>>,
        }

        #[allow(non_snake_case)]
        impl IFileDialogEvents_Impl for WpfLike_Impl {
            fn OnFileOk(&self, pfd: Ref<IFileDialog>) -> Result<()> {
                let d = pfd.ok()?;
                let window = unsafe { d.cast::<IOleWindow>()?.GetWindow()? };
                let path = unsafe { d.GetResult()?.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING)?.to_string()? };
                *self.got.borrow_mut() = Some((window.0 as isize, path));
                Ok(())
            }
            fn OnFolderChanging(&self, _: Ref<IFileDialog>, _: Ref<IShellItem>) -> Result<()> {
                Ok(())
            }
            fn OnFolderChange(&self, _: Ref<IFileDialog>) -> Result<()> {
                Ok(())
            }
            fn OnSelectionChange(&self, _: Ref<IFileDialog>) -> Result<()> {
                Ok(())
            }
            fn OnShareViolation(&self, _: Ref<IFileDialog>, _: Ref<IShellItem>) -> Result<FDE_SHAREVIOLATION_RESPONSE> {
                Ok(FDESVR_DEFAULT)
            }
            fn OnTypeChange(&self, _: Ref<IFileDialog>) -> Result<()> {
                Ok(())
            }
            fn OnOverwrite(&self, _: Ref<IFileDialog>, _: Ref<IShellItem>) -> Result<FDE_OVERWRITE_RESPONSE> {
                Ok(FDEOR_DEFAULT)
            }
        }

        /// An app's sink that remembers which dialog it was told about, and refuses the file (S_FALSE) as an app that checks it does.
        #[implement(IFileDialogEvents)]
        struct Remembers {
            told: std::rc::Rc<RefCell<Vec<*mut c_void>>>,
        }

        #[allow(non_snake_case)]
        impl IFileDialogEvents_Impl for Remembers_Impl {
            fn OnFileOk(&self, pfd: Ref<IFileDialog>) -> Result<()> {
                self.told.borrow_mut().push(pfd.ok()?.as_raw());
                Err(windows::core::Error::from_hresult(S_FALSE))
            }
            fn OnFolderChanging(&self, _: Ref<IFileDialog>, _: Ref<IShellItem>) -> Result<()> {
                Ok(())
            }
            fn OnFolderChange(&self, _: Ref<IFileDialog>) -> Result<()> {
                Ok(())
            }
            fn OnSelectionChange(&self, _: Ref<IFileDialog>) -> Result<()> {
                Ok(())
            }
            fn OnShareViolation(&self, _: Ref<IFileDialog>, _: Ref<IShellItem>) -> Result<FDE_SHAREVIOLATION_RESPONSE> {
                Ok(FDESVR_DEFAULT)
            }
            fn OnTypeChange(&self, pfd: Ref<IFileDialog>) -> Result<()> {
                self.told.borrow_mut().push(pfd.ok()?.as_raw());
                Ok(())
            }
            fn OnOverwrite(&self, _: Ref<IFileDialog>, _: Ref<IShellItem>) -> Result<FDE_OVERWRITE_RESPONSE> {
                Ok(FDEOR_DEFAULT)
            }
        }

        /// Issue 163: what Windows' dialog tells the app's sink names the dialog the app holds, and the app's answer comes back whole.
        #[test]
        fn windows_dialog_events_reach_the_app_with_its_own_dialog() {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            let dialog: IFileSaveDialog = Dialog::new(true).unwrap().into();
            let mine = dialog.cast::<IFileDialog>().unwrap();
            let told = std::rc::Rc::new(RefCell::new(Vec::new()));
            let sink: IFileDialogEvents = Remembers { told: told.clone() }.into();
            let theirs = real_dialog(&FileSaveDialog).unwrap();
            let relay: IFileDialogEvents =
                Relay {
                    app: sink,
                    me: mine.as_raw(),
                    me_custom: dialog.cast::<IFileDialogCustomize>().unwrap().as_raw(),
                    suppress: Rc::new(Cell::new(0)),
                }
                .into();
            // Windows' dialog calls the relay with ITSELF
            let ok = unsafe { (Interface::vtable(&relay).OnFileOk)(Interface::as_raw(&relay), Interface::as_raw(&theirs)) };
            let _ = unsafe { relay.OnTypeChange(&theirs) };
            assert_eq!(ok, S_FALSE, "the app's refusal reaches Windows' dialog");
            assert_eq!(*told.borrow(), vec![mine.as_raw(), mine.as_raw()], "the app is told about the dialog it holds");
            // and the dialog answers what Windows' does
            assert!(dialog.cast::<IFileDialog2>().is_ok() && dialog.cast::<windows::Win32::System::Ole::IObjectWithSite>().is_ok());
        }

        /// A hosted picker's default collected list carries System.Security.EncryptionOwners, an
        /// innate (read-only) property: Windows' dialog gives no field for it, and ours must not either.
        #[test]
        fn an_innate_property_gets_no_collected_field() {
            use windows::Win32::UI::Shell::PropertiesSystem::PSGetPropertyDescriptionByName;
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            let description = |name: &str| {
                let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
                let mut ptr = std::ptr::null_mut();
                unsafe { PSGetPropertyDescriptionByName(PCWSTR(wide.as_ptr()), &IPropertyDescription::IID, &mut ptr) }.unwrap();
                unsafe { IPropertyDescription::from_raw(ptr) }
            };
            assert!(collected_property(&description("System.Security.EncryptionOwners"), None).is_none());
            let title = collected_property(&description("System.Title"), None).expect("a writable text property has a field");
            assert_eq!(title.canonical, "System.Title");
            assert_eq!(title.vt, u32::from(VT_LPWSTR.0));
        }

        /// FreeCAD asks Windows' dialog for its private options; ours answers them too. (A hosted
        /// picker gets Windows' own object for this and its other private interfaces, see `REAL_DIALOGS`.)
        #[test]
        fn windows_private_dialog_options_interface_is_answered() {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            // Windows' own layout: IUnknown then these four, nothing else
            assert_eq!(size_of::<IFileDialogPrivateW10_Vtbl>(), 7 * size_of::<usize>());
            let dialog: IFileSaveDialog = Dialog::new(true).unwrap().into();
            let private = dialog.cast::<IFileDialogPrivateW10>().expect("the private interface");
            let mut before = 0u32;
            assert_eq!(unsafe { private.GetPrivateOptions(&mut before) }, S_OK);
            const FDPO_DONT_FORCE_SHOW_EXTS: u32 = 0x10;
            assert_eq!(unsafe { private.SetPrivateOptions(before | FDPO_DONT_FORCE_SHOW_EXTS) }, S_OK);
            let mut after = 0u32;
            assert_eq!(unsafe { private.GetPrivateOptions(&mut after) }, S_OK);
            assert_eq!(after & FDPO_DONT_FORCE_SHOW_EXTS, FDPO_DONT_FORCE_SHOW_EXTS);
            assert_eq!(unsafe { private.HideControlsForHostedPickerProviderApp() }, S_OK);
            assert_eq!(unsafe { private.EnableControlsForHostedPickerProviderApp() }, S_OK);
        }

        #[test]
        fn a_wpf_app_reads_the_picked_path_in_on_file_ok() {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            let dialog: IFileSaveDialog = Dialog::new(true).unwrap().into();
            let got = std::rc::Rc::new(RefCell::new(None));
            let sink: IFileDialogEvents = WpfLike { got: got.clone() }.into();
            unsafe {
                dialog.Advise(&sink).unwrap();
                dialog.SetFileName(w!("default name.mp4")).unwrap();
            }
            // (the temp folder by its long name: on a machine whose profile folder has a short alias, as GitHub's runners do
            // (`RUNNER~1`), the shell item gives the path back long; issue 186)
            let temp = std::env::temp_dir();
            let temp = temp.canonicalize().map(|p| std::path::PathBuf::from(p.to_string_lossy().trim_start_matches(r"\\?\"))).unwrap_or(temp);
            let picked = temp.join("rf-dialog-wpf-test.mp4").to_string_lossy().into_owned();
            CANNED.with(|c| *c.borrow_mut() = Some(crate::proto::Response { ok: true, paths: vec![picked.clone()], filter_index: 1, windows: false, ..Default::default() }));
            // (no owner window: the "dialog window" is then the null window, as the app's own would be)
            unsafe { dialog.Show(None).unwrap() };
            let (_, path) = got.borrow().clone().expect("OnFileOk ran and read the result");
            assert_eq!(path, picked, "the app gets the path picked in rustyfiles, not its own default name");
            // outside Show, Windows' dialog answers (it has no window: an error, not a stale owner)
            let _ = unsafe { dialog.cast::<IOleWindow>().unwrap().GetWindow() };
        }

        /// A Qt 6 app's sink: it keeps the folder only from OnFolderChanging, and reads it in OnFileOk (issue 1107).
        #[implement(IFileDialogEvents)]
        struct QtLike {
            folder: std::rc::Rc<RefCell<Option<String>>>,
            at_ok: std::rc::Rc<RefCell<Option<String>>>,
        }

        #[allow(non_snake_case)]
        impl IFileDialogEvents_Impl for QtLike_Impl {
            fn OnFileOk(&self, _: Ref<IFileDialog>) -> Result<()> {
                *self.at_ok.borrow_mut() = self.folder.borrow().clone();
                Ok(())
            }
            fn OnFolderChanging(&self, _: Ref<IFileDialog>, folder: Ref<IShellItem>) -> Result<()> {
                let path = unsafe { folder.ok()?.GetDisplayName(SIGDN_FILESYSPATH)?.to_string()? };
                *self.folder.borrow_mut() = Some(path);
                Ok(())
            }
            fn OnFolderChange(&self, _: Ref<IFileDialog>) -> Result<()> {
                Ok(())
            }
            fn OnSelectionChange(&self, _: Ref<IFileDialog>) -> Result<()> {
                Ok(())
            }
            fn OnShareViolation(&self, _: Ref<IFileDialog>, _: Ref<IShellItem>) -> Result<FDE_SHAREVIOLATION_RESPONSE> {
                Ok(FDESVR_DEFAULT)
            }
            fn OnTypeChange(&self, _: Ref<IFileDialog>) -> Result<()> {
                Ok(())
            }
            fn OnOverwrite(&self, _: Ref<IFileDialog>, _: Ref<IShellItem>) -> Result<FDE_OVERWRITE_RESPONSE> {
                Ok(FDEOR_DEFAULT)
            }
        }

        /// Issue 1107: a folder picked in rustyfiles reaches a Qt 6 app (Free Download Manager), which knows the folder only from
        /// OnFolderChanging; a file picked tells the folder it is in.
        #[test]
        fn a_qt_app_is_told_the_folder_of_the_pick_before_on_file_ok() {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            // (the temp folder by its long name, as in the WPF test above)
            let temp = std::env::temp_dir();
            let temp = temp.canonicalize().map(|p| std::path::PathBuf::from(p.to_string_lossy().trim_start_matches(r"\\?\"))).unwrap_or(temp);
            let dir = temp.join(format!("rf-dialog-qt-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let dir_s = dir.to_string_lossy().into_owned();
            for folder_picker in [true, false] {
                let dialog: IFileOpenDialog = Dialog::new(false).unwrap().into();
                let (folder, at_ok) = (std::rc::Rc::new(RefCell::new(None)), std::rc::Rc::new(RefCell::new(None)));
                let sink: IFileDialogEvents = QtLike { folder: folder.clone(), at_ok: at_ok.clone() }.into();
                unsafe {
                    dialog.Advise(&sink).unwrap();
                    if folder_picker {
                        dialog.SetOptions(FOS_PICKFOLDERS).unwrap();
                    }
                }
                let picked = if folder_picker { dir_s.clone() } else { dir.join("a file.txt").to_string_lossy().into_owned() };
                CANNED.with(|c| *c.borrow_mut() = Some(crate::proto::Response { ok: true, paths: vec![picked], filter_index: 1, windows: false, ..Default::default() }));
                unsafe { dialog.Show(None).unwrap() };
                assert_eq!(at_ok.borrow().as_deref(), Some(dir_s.as_str()), "folder picker: {folder_picker}");
            }
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn request_extracts_folder_from_absolute_file_name() {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            let d = Dialog::new(true).unwrap();
            let full_file = std::path::PathBuf::from(r"C:\Projects\AE\project.aep");
            d.st.borrow_mut().file_name = full_file.to_string_lossy().into_owned();
            let req = d.request(HWND::default());
            assert_eq!(req.folder, Some(r"C:\Projects\AE".to_string()));
            assert_eq!(req.file_name, "project.aep");
        }

        #[test]
        fn a_shell_item_without_a_path_still_makes_an_item_array() {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            let parsing = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
            let items = items_for(&[parsing.to_string()]).expect("the shell item array is made");
            assert_eq!(unsafe { items.GetCount() }.unwrap_or(0), 1);
            let item = unsafe { items.GetItemAt(0) }.expect("the item is in the array");
            assert_eq!(parsing_name(&item).as_deref(), Some(parsing));
        }

        #[test]
        fn a_shell_folder_without_a_path_keeps_its_parsing_name() {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            let parsing = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
            let item: IShellItem = unsafe {
                SHCreateItemFromParsingName(
                    w!("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"),
                    None::<&IBindCtx>,
                )
            }
            .expect("This PC is a shell item");
            assert_eq!(item_folder_name(&item).as_deref(), Some(parsing));
        }

        /// The fast path the app's `IShellItemFilter` uses: a child parsed by its name inside
        /// the bound folder is the same shell item (its file-system path is checked).
        #[test]
        fn a_child_item_parsed_inside_its_folder_is_the_file() {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            let dir = std::env::temp_dir().join(format!("rf-dialog-child-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            // (the shell answers the long path; `temp_dir` can arrive as its 8.3 name on CI)
            let dir = std::fs::canonicalize(&dir).expect("the temp folder");
            let dir = std::path::PathBuf::from(dir.to_string_lossy().trim_start_matches(r"\\?\").to_string());
            let path = dir.join("a.txt");
            std::fs::write(&path, "x").unwrap();
            let dir_text = dir.to_string_lossy().into_owned();
            let path_text = path.to_string_lossy().into_owned();
            let bound = child_folder(&dir_text).expect("the folder binds");
            let item = child_item(&bound, &path_text).expect("the child parses by its name");
            assert_eq!(item_path(&item).as_deref(), Some(path_text.as_str()));
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// A collected property that is not a string: the user's text is turned into the
        /// property's own type (here `VT_UI4`), so `GetProperties` hands the app a number.
        #[test]
        fn a_collected_field_turns_text_into_its_property_type() {
            use windows::Win32::System::Com::StructuredStorage::PropVariantToString;
            use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
            use windows::Win32::System::Variant::{VT_FILETIME, VT_UI4};
            // (the coercion goes through the property system's COM objects)
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok().unwrap();
            fn key(name: &str) -> PROPERTYKEY {
                let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
                let mut key = PROPERTYKEY::default();
                unsafe { PSGetPropertyKeyFromName(PCWSTR(wide.as_ptr()), &mut key) }.unwrap();
                key
            }
            let rating = key("System.Rating");
            let mut pv = propvariant_typed(&rating, "42", 19).expect("VT_UI4");
            assert_eq!(unsafe { pv.Anonymous.Anonymous.vt }, VT_UI4, "the coercion gives the canonical type");
            let mut buf = [0u16; 64];
            unsafe { PropVariantToString(&pv, &mut buf) }.unwrap();
            unsafe { let _ = PropVariantClear(&mut pv); }
            let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
            assert_eq!(String::from_utf16_lossy(&buf[..n]), "42");
            assert!(propvariant_typed(&rating, "not a number", 19).is_none(), "unreadable text leaves the app's value");
            let keywords = key("System.Keywords");
            let mut words = propvariant_typed(&keywords, "alpha; beta", 0x101F).expect("a string vector");
            let (vt, count) = unsafe {
                (words.Anonymous.Anonymous.vt.0, words.Anonymous.Anonymous.Anonymous.calpstr.cElems)
            };
            assert_eq!(vt, 0x101F, "a string vector");
            assert_eq!(count, 2, "the property system's list separator is ';'");
            unsafe { let _ = PropVariantClear(&mut words); }
            let mut one = propvariant_typed(&keywords, "alpha, beta", 0x101F).expect("a one-value vector");
            assert_eq!(unsafe { one.Anonymous.Anonymous.Anonymous.calpstr.cElems }, 1, "a comma is not the separator");
            unsafe { let _ = PropVariantClear(&mut one); }
            let mut empty = propvariant_typed(&keywords, "", 0x101F).expect("an empty vector");
            assert_eq!(unsafe { empty.Anonymous.Anonymous.vt.0 }, 0, "clearing the list gives VT_EMPTY");
            unsafe { let _ = PropVariantClear(&mut empty); }

            // A date is the kind of text `PropVariantChangeType` did not parse; the property
            // system's own coercion does, as its property field does.
            let taken = key("System.Photo.DateTaken");
            let mut date = propvariant_typed(&taken, "2024-05-06 07:08:09", 64).expect("a date");
            assert_eq!(unsafe { date.Anonymous.Anonymous.vt }, VT_FILETIME);
            unsafe { let _ = PropVariantClear(&mut date); }
            unsafe { CoUninitialize() };
        }
    }

    /// Apps that get Windows' own dialog object, untouched (not wrapped), whatever they do with it.
    /// * SLDWORKS.exe: SolidWorks' "Save as PDF" failed with the wrapper in between, although Windows' dialog itself was shown (it adds
    ///   its own controls) (issue 163: "Corrupts the ability of my CAD software from being able to save a drawing as a pdf").
    /// * WindowsTerminal.exe: Terminal crashed a few seconds after its icon picker opened rustyfiles' window (issue 1162: Windows 11
    ///   24H2 26100.9711, Terminal 1.25; "Application Error" in Windows.UI.Xaml.dll, exception 0xC000027B, a stowed exception of
    ///   XAML's, while our window was up and the app's thread waited in Show). The same calls made by a plain program here pick and
    ///   return normally, so it is something of Terminal's XAML while its UI thread pumps inside our Show. Until that is found, Terminal
    ///   keeps Windows' dialog.
    ///
    /// PickerHost.exe (packaged apps' FileSavePicker / FileOpenPicker, Snipping Tool's Save as) used to be here too: it gets
    /// our dialog object now, and the private picker interfaces it asks for from Windows' own object (see `REAL_DIALOGS`).
    const UNTOUCHED: [&str; 2] = ["SLDWORKS.exe", "WindowsTerminal.exe"];

    /// Modules other programs put into every app that hook Windows' dialog object: where one is loaded, the app gets Windows' own
    /// class straight from comdlg32.dll (not even our factory), so the object it hooks is the one it expects.
    /// * SecurityEv_x64.dll / SecurityEv.dll: Sangfor's DLP agent (EAIO). Word crashed in it on start whenever our dialog was
    ///   registered, and started normally without (issue 625).
    const HOOKED_BY: [PCWSTR; 2] = [w!("SecurityEv_x64.dll"), w!("SecurityEv.dll")];

    /// Windows' own shell processes: they get Windows' class straight from comdlg32.dll, so none of our code runs in them. With the
    /// dialog registered, explorer.exe and sihost.exe crashed again and again on one PC from 1.0.7 on, which took down the Start menu, the
    /// taskbar and packaged apps; with only the dialog turned off they ran normally (issue 977). The shell has no Open / Save dialog a
    /// user would want rustyfiles in, so it is never wrapped there.
    const SHELL: [&str; 12] = [
        "explorer.exe",
        "sihost.exe",
        "ShellExperienceHost.exe",
        "StartMenuExperienceHost.exe",
        "ShellHost.exe",
        "SearchHost.exe",
        "SearchApp.exe",
        "TextInputHost.exe",
        "ApplicationFrameHost.exe",
        "RuntimeBroker.exe",
        "LockApp.exe",
        "taskhostw.exe",
    ];

    pub(crate) fn is_shell(exe: &str) -> bool {
        SHELL.iter().any(|s| exe.eq_ignore_ascii_case(s))
    }

    /// The first of [`HOOKED_BY`] loaded in this process.
    pub(crate) fn hooked_by() -> Option<String> {
        HOOKED_BY.iter().find(|m| unsafe { GetModuleHandleW(**m) }.is_ok()).map(|m| wstr(m))
    }

    #[implement(IClassFactory)]
    struct Factory {
        save: bool,
    }

    impl IClassFactory_Impl for Factory_Impl {
        fn CreateInstance(&self, outer: Ref<IUnknown>, iid: *const GUID, object: *mut *mut c_void) -> Result<()> {
            if object.is_null() || iid.is_null() {
                return Err(E_POINTER.into());
            }
            unsafe { *object = std::ptr::null_mut() };
            if outer.is_some() {
                return Err(CLASS_E_NOAGGREGATION.into());
            }
            // some apps need Windows' own dialog object (see UNTOUCHED), and the user may have chosen it for others (issue 371)
            let exe = exe_name();
            let listed = || {
                crate::proto::windows_apps_path().and_then(|p| std::fs::read_to_string(p).ok()).is_some_and(|t| crate::proto::windows_app_listed(&t, &exe))
            };
            let env_bypass = || crate::env_bypass_enabled(std::env::var("RUSTYFILES_WINDOWS_DIALOG").ok().as_deref());
            if let Some(app) = UNTOUCHED
                .iter()
                .copied()
                .find(|a| exe.eq_ignore_ascii_case(a))
                .or_else(|| env_bypass().then_some("RUSTYFILES_WINDOWS_DIALOG"))
                .or_else(|| listed().then_some("listed by the user"))
            {
                crate::log(&format!("create: {app}, Windows' dialog"));
                let real = real_dialog(if self.save { &FileSaveDialog } else { &FileOpenDialog })?;
                return unsafe { real.query(iid, object).ok() };
            }
            let unk = make(self.save)?;
            unsafe { unk.query(iid, object).ok() }
        }
        fn LockServer(&self, _lock: WBOOL) -> Result<()> {
            Ok(())
        }
    }

    /// COM entry point: our two classes.
    ///
    /// # Safety
    /// Called by COM with valid pointers.
    #[unsafe(no_mangle)]
    pub unsafe extern "system" fn DllGetClassObject(clsid: *const GUID, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if clsid.is_null() || iid.is_null() || out.is_null() {
            return E_POINTER;
        }
        unsafe { *out = std::ptr::null_mut() };
        let save = match unsafe { *clsid } {
            c if c == FileOpenDialog => false,
            c if c == FileSaveDialog => true,
            _ => return CLASS_E_CLASSNOTAVAILABLE,
        };
        if is_shell(&exe_name()) {
            return match comdlg32_class_object() {
                Ok(f) => unsafe { f(clsid, iid, out) },
                Err(e) => e.code(),
            };
        }
        if let Some(m) = hooked_by() {
            crate::log(&format!("create: {m} is loaded, Windows' dialog class"));
            return match comdlg32_class_object() {
                Ok(f) => unsafe { f(clsid, iid, out) },
                Err(e) => e.code(),
            };
        }
        let f: IClassFactory = Factory { save }.into();
        unsafe { f.query(iid, out) }
    }

    /// Kept loaded: the app may still hold objects, and loading is cheap.
    #[unsafe(no_mangle)]
    pub extern "system" fn DllCanUnloadNow() -> HRESULT {
        S_FALSE
    }

    #[allow(dead_code)]
    const _: (HRESULT, HRESULT) = (S_OK, E_NOINTERFACE);
}

/// Whether `RUSTYFILES_WINDOWS_DIALOG` enables native Windows dialogs for this process and its children.
pub(crate) fn env_bypass_enabled(val: Option<&str>) -> bool {
    val.map(str::trim).is_some_and(|v| v.eq_ignore_ascii_case("1") || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes") || v.eq_ignore_ascii_case("on"))
}

#[cfg(test)]
mod tests {
    use super::env_bypass_enabled;

    #[test]
    fn env_bypass_parses_truthy_values_only() {
        assert!(env_bypass_enabled(Some("1")));
        assert!(env_bypass_enabled(Some(" true ")));
        assert!(env_bypass_enabled(Some("YES")));
        assert!(env_bypass_enabled(Some("On")));
        assert!(!env_bypass_enabled(None));
        assert!(!env_bypass_enabled(Some("")));
        assert!(!env_bypass_enabled(Some("0")));
        assert!(!env_bypass_enabled(Some("false")));
    }
}
