//! "rustyfiles in Open / Save dialogs": registers rustyfiles_dialog.dll (crates/rf-dialog) as the
//! COM server of Windows' FileOpenDialog and FileSaveDialog classes, per user (HKCU, no admin).
//! 64-bit apps read `Software\Classes\CLSID`; 32-bit apps read the WOW64 view,
//! `Software\Classes\WOW6432Node\CLSID`, and load the x86 DLL registered there. Apps running as
//! administrator don't read per-user COM registrations and keep Windows' own dialog.

use windows_registry::CURRENT_USER;

pub const CLASSES: &str = r"Software\Classes";
/// The registry view 32-bit processes read: under WOW64 redirection a 32-bit app looks for a
/// per-user in-process server here, never at the 64-bit key above (and vice versa).
pub const CLASSES_X86: &str = r"Software\Classes\WOW6432Node";
pub const DLL_NAME: &str = "rustyfiles_dialog.dll";
/// The 32-bit build shipped beside the 64-bit one (the two can't share a file name).
pub const DLL_NAME_X86: &str = "rustyfiles_dialog_x86.dll";
const CLSIDS: [&str; 2] = ["{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}", "{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}"];

fn server_key(classes_root: &str, clsid: &str) -> String {
    format!(r"{classes_root}\CLSID\{clsid}\InprocServer32")
}

fn registered(classes_root: &str, clsid: &str) -> Option<String> {
    CURRENT_USER.open(server_key(classes_root, clsid)).and_then(|k| k.get_string("")).ok()
}

fn ours(path: &str) -> bool {
    let path = path.to_lowercase();
    path.ends_with(DLL_NAME) || path.ends_with(DLL_NAME_X86)
}

/// Points both classes at `dll`.
pub fn enable(dll: &str, classes_root: &str) -> anyhow::Result<()> {
    anyhow::ensure!(std::path::Path::new(dll).exists(), "{dll} not found");
    for c in CLSIDS {
        let k = CURRENT_USER.create(server_key(classes_root, c))?;
        k.set_string("", dll)?;
        k.set_string("ThreadingModel", "Apartment")?;
    }
    Ok(())
}

/// Removes our registrations (Windows' own dialog comes back); someone else's stays.
pub fn disable(classes_root: &str) -> anyhow::Result<()> {
    for c in CLSIDS {
        if registered(classes_root, c).is_some_and(|p| ours(&p)) {
            let _ = CURRENT_USER.remove_tree(format!(r"{classes_root}\CLSID\{c}"));
        }
    }
    Ok(())
}

/// The DLL paths the two classes are registered with now (ours or someone else's).
pub fn registered_paths(classes_root: &str) -> Vec<String> {
    CLSIDS.iter().filter_map(|c| registered(classes_root, c)).collect()
}

/// Whether either class is registered with our DLL (working or not).
pub fn any_ours(classes_root: &str) -> bool {
    CLSIDS.iter().any(|c| registered(classes_root, c).is_some_and(|p| ours(&p)))
}

/// Removes a registration of ours whose DLL no longer exists: on it every app's Open/Save dialog fails, and some apps crash
/// (issue 82). Windows' own dialog comes back. True when it removed one.
pub fn drop_dangling(classes_root: &str) -> bool {
    let dangling = CLSIDS.iter().any(|c| registered(classes_root, c).is_some_and(|p| ours(&p) && !std::path::Path::new(&p).exists()));
    dangling && disable(classes_root).is_ok()
}

pub fn is_enabled(classes_root: &str) -> bool {
    CLSIDS.iter().all(|c| registered(classes_root, c).is_some_and(|p| ours(&p)))
}

/// Whether the dialogs are on: both classes registered in either view (a partial state still
/// means the setting is on; the app completes it at the next start).
pub fn is_enabled_any(classes_root: &str, classes_x86_root: &str) -> bool {
    is_enabled(classes_root) || is_enabled(classes_x86_root)
}

/// While enabled: registers `dll` if the registration points anywhere else (a newer build, a
/// new install). True when it changed something.
pub fn point_to(dll: &str, classes_root: &str) -> bool {
    let differs = CLSIDS.iter().any(|c| registered(classes_root, c).is_none_or(|p| !p.eq_ignore_ascii_case(dll)));
    is_enabled(classes_root) && differs && enable(dll, classes_root).is_ok()
}

/// While enabled, a DLL that moved (reinstalled elsewhere, rebuilt) would leave every app's
/// file dialog broken: point the registration at `dll`. True when it changed something.
pub fn heal(dll: &str, classes_root: &str) -> bool {
    let stale = CLSIDS.iter().any(|c| registered(classes_root, c).is_some_and(|p| ours(&p) && !p.eq_ignore_ascii_case(dll) && !std::path::Path::new(&p).exists()));
    stale && std::path::Path::new(dll).exists() && enable(dll, classes_root).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enable_disable_heal_in_scratch_key() {
        let root = format!(r"Software\rustyfiles-dlg-test-{}\Classes", std::process::id());
        let dir = std::env::temp_dir().join(format!("rf-dlg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dll = dir.join(DLL_NAME);
        std::fs::write(&dll, b"x").unwrap();
        let dll = dll.to_string_lossy().into_owned();
        assert!(!is_enabled(&root));
        enable(&dll, &root).unwrap();
        assert!(is_enabled(&root));
        assert_eq!(CURRENT_USER.open(server_key(&root, CLSIDS[1])).unwrap().get_string("ThreadingModel").unwrap(), "Apartment");
        // the DLL moved: heal points at the new one
        let moved = dir.join("yeni").join(DLL_NAME);
        std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
        std::fs::rename(&dll, &moved).unwrap();
        let moved = moved.to_string_lossy().into_owned();
        assert!(heal(&moved, &root));
        assert_eq!(registered(&root, CLSIDS[0]).as_deref(), Some(moved.as_str()));
        assert!(!heal(&moved, &root));
        // the DLL vanished (a virus scanner, a broken update): the registration goes rather than breaking every app's dialog
        assert!(!drop_dangling(&root));
        std::fs::remove_file(&moved).unwrap();
        assert!(drop_dangling(&root));
        assert!(!any_ours(&root) && registered_paths(&root).is_empty());
        std::fs::write(&moved, b"x").unwrap();
        enable(&moved, &root).unwrap();
        disable(&root).unwrap();
        assert!(!is_enabled(&root));
        // someone else's server stays
        let k = CURRENT_USER.create(server_key(&root, CLSIDS[0])).unwrap();
        k.set_string("", r"C:\Other\dialog.dll").unwrap();
        disable(&root).unwrap();
        assert!(registered(&root, CLSIDS[0]).is_some());
        let _ = CURRENT_USER.remove_tree(format!(r"Software\rustyfiles-dlg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_64_and_32_bit_views_are_registered_separately() {
        let root = format!(r"Software\rustyfiles-dlg-test-{}-views", std::process::id());
        let classes = format!(r"{root}\Classes");
        let classes_x86 = format!(r"{root}\Classes\WOW6432Node");
        let dir = std::env::temp_dir().join(format!("rf-dlg-views-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dll = dir.join(DLL_NAME);
        std::fs::write(&dll, b"x").unwrap();
        let dll = dll.to_string_lossy().into_owned();
        enable(&dll, &classes).unwrap();
        assert!(is_enabled(&classes));
        assert!(!is_enabled(&classes_x86), "the 32-bit view stays untouched");
        enable(&dll, &classes_x86).unwrap();
        assert!(is_enabled(&classes) && is_enabled(&classes_x86));
        disable(&classes_x86).unwrap();
        assert!(is_enabled(&classes) && !is_enabled(&classes_x86));
        disable(&classes).unwrap();
        let _ = CURRENT_USER.remove_tree(&root);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
