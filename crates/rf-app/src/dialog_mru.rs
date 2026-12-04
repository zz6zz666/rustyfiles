//! The file name combo box's history, as Windows' own Open / Save dialog keeps it: per file
//! extension under `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\ComDlg32\OpenSavePidlMRU`,
//! plus the all-files (`*`) list Windows writes for every answer.
//!
//! Each value is a shell PIDL (the dialog's own form, not a path), and `MRUListEx` is the order:
//! the newest value's index first, `0xFFFFFFFF` ending the list. The picker reads the list for
//! the chosen file type and writes a picked file back to that type's list and to `*`, so native
//! dialogs and the picker share the same history (the drop-down the native name box has).

use std::path::{Path, PathBuf};

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{GPFIDL_DEFAULT, SHGetPathFromIDListEx, SHParseDisplayName, SHSimpleIDListFromPath};
use windows::core::PCWSTR;
use windows_registry::{CURRENT_USER, Type};

const ROOT: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\ComDlg32\OpenSavePidlMRU";

/// The number of names Windows keeps per list.
const MRU_MAX: usize = 20;

/// The extension key native uses for a filter spec: the extension of its first `*.ext`
/// (`*.nb;*.m` -> `nb`; `*.tar.gz` -> `gz`, the file's own extension, not the whole tail), and
/// `*` for `*.*` / `*` (Windows keeps an all-files list under that key). Pure.
pub(crate) fn extension_for_filter(spec: &str) -> String {
    for pattern in spec.split(';') {
        let pattern = pattern.trim();
        if pattern == "*" || pattern == "*.*" {
            return "*".to_string();
        }
        if let Some(rest) = pattern.strip_prefix("*.")
            && !rest.is_empty()
            && !rest.contains(['*', '?', '\\', '/'])
        {
            let ext = rest.rsplit('.').next().unwrap_or(rest);
            if !ext.is_empty() {
                return ext.to_ascii_lowercase();
            }
        }
    }
    "*".to_string()
}

/// The `MRUListEx` order, without its terminator. Pure.
fn parse_order(bytes: &[u8]) -> Vec<u32> {
    let mut out = Vec::new();
    for chunk in bytes.chunks_exact(4) {
        let value = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        if value == u32::MAX {
            break;
        }
        out.push(value);
    }
    out
}

/// The paths the order names, decoded by `decode` and in that order (the newest first). A value
/// that is gone or that the shell cannot turn into a file-system path is skipped. Pure.
fn entries_in_order(
    order: &[u8],
    mut value: impl FnMut(u32) -> Option<Vec<u8>>,
    decode: impl Fn(&[u8]) -> Option<PathBuf>,
) -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for index in parse_order(order) {
        let Some(bytes) = value(index) else { continue };
        let Some(path) = decode(&bytes) else { continue };
        let key = path.to_string_lossy().to_ascii_lowercase();
        if seen.insert(key) {
            out.push(path);
            if out.len() == MRU_MAX {
                break;
            }
        }
    }
    out
}

/// The file name history for a filter spec, newest first. Empty when Windows has none for that
/// type. An all-files filter reads the `*` list; another type reads only its own extension's
/// list (the `*` list is what an "All files" dialog offers). Reads the user's registry; the
/// shell path decoding needs no COM object.
pub(crate) fn recent_paths(spec: &str) -> Vec<PathBuf> {
    let ext = extension_for_filter(spec);
    recent_paths_from_key(&format!(r"{}\{ext}", root()))
}

/// The key the history lives under. The smoke suite points it at a key of its own, so a test
/// never reads or changes the user's real history.
fn root() -> String {
    std::env::var("RUSTYFILES_MRU_ROOT").unwrap_or_else(|_| ROOT.to_string())
}

/// [`recent_paths`] for a given registry key (the tests give their own key).
fn recent_paths_from_key(key_path: &str) -> Vec<PathBuf> {
    let Ok(key) = CURRENT_USER.open(key_path) else { return Vec::new() };
    let Ok(order) = key.get_value("MRUListEx") else { return Vec::new() };
    entries_in_order(
        &order,
        |index| key.get_value(index.to_string()).ok().map(|value| value.to_vec()),
        |bytes| pidl_path(bytes),
    )
}

/// Adds the files the dialog just answered to Windows' history, as the native dialog does. A file
/// that is already in a list moves to the front; a new one gets the next value index. Windows
/// writes every answer to the all-files (`*`) list and, when the name has one, the extension's
/// list; the all-files list is what an "All files" dialog offers next time. A Save answer need
/// not exist yet, so this does not test the file.
pub(crate) fn remember(paths: &[PathBuf]) {
    for path in paths {
        remember_in(&root(), path);
    }
}

fn remember_in(root: &str, path: &Path) {
    remember_one_in(&format!(r"{}\*", root), path);
    if let Some(ext) = path.extension().and_then(|e| e.to_str()).filter(|e| !e.is_empty()) {
        remember_one_in(&format!(r"{}\{}", root, ext.to_ascii_lowercase()), path);
    }
}

fn remember_one_in(key_path: &str, path: &Path) {
    let Ok(key) = CURRENT_USER.create(key_path) else { return };
    let order = key.get_value("MRUListEx").ok().map(|value| parse_order(&value)).unwrap_or_default();
    let Some(bytes) = path_pidl(path) else { return };
    let mut found = None;
    let mut next = 0u32;
    for &index in &order {
        next = next.max(index.saturating_add(1));
        if let Ok(value) = key.get_value(index.to_string())
            && let Some(known) = pidl_path(&value)
            && known.as_os_str().eq_ignore_ascii_case(path.as_os_str())
        {
            found = Some(index);
        }
    }
    let index = match found {
        Some(index) => index,
        None => {
            // (a value removed from the order still owns its name; step over it)
            while key.get_value(next.to_string()).is_ok() {
                next = next.saturating_add(1);
            }
            if key.set_bytes(next.to_string(), Type::Bytes, &bytes).is_err() {
                return;
            }
            next
        }
    };
    let mut order_bytes = Vec::with_capacity((order.len().min(MRU_MAX - 1) + 2) * 4);
    order_bytes.extend_from_slice(&index.to_le_bytes());
    for &old in order.iter().filter(|&&old| old != index).take(MRU_MAX - 1) {
        order_bytes.extend_from_slice(&old.to_le_bytes());
    }
    order_bytes.extend_from_slice(&u32::MAX.to_le_bytes());
    let _ = key.set_bytes("MRUListEx", Type::Bytes, &order_bytes);
}

/// The bytes Windows' registry stores for a path: a shell PIDL. `None` when the shell cannot
/// name the path.
fn path_pidl(path: &Path) -> Option<Vec<u8>> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
    let parsed = unsafe { SHParseDisplayName(PCWSTR(wide.as_ptr()), None, &mut pidl, 0, None) }.is_ok() && !pidl.is_null();
    // (a Save name does not exist yet; the shell can still make the file's item id from the
    // parent's, which is what Windows' dialog stores for it)
    if !parsed {
        pidl = unsafe { SHSimpleIDListFromPath(PCWSTR(wide.as_ptr())) };
    }
    if pidl.is_null() {
        return None;
    }
    let bytes = unsafe { pidl_bytes(pidl) };
    unsafe { CoTaskMemFree(Some(pidl.cast())) };
    Some(bytes)
}

unsafe fn pidl_bytes(pidl: *const ITEMIDLIST) -> Vec<u8> {
    let mut len = 0usize;
    loop {
        let cb = unsafe { (pidl as *const u8).add(len).cast::<u16>().read_unaligned() } as usize;
        if cb == 0 {
            len += 2;
            break;
        }
        len += cb;
        if len > 64 * 1024 {
            return Vec::new();
        }
    }
    unsafe { std::slice::from_raw_parts(pidl as *const u8, len) }.to_vec()
}

/// The path a stored PIDL names, or `None` for anything the file-system namespace does not hold.
fn pidl_path(bytes: &[u8]) -> Option<PathBuf> {
    if bytes.len() < 2 {
        return None;
    }
    // (the registry value ends with the PIDL's two zero bytes; a truncated one is extended so the
    // shell does not read past it)
    let mut owned;
    let bytes = if bytes.ends_with(&[0, 0]) {
        bytes
    } else {
        owned = bytes.to_vec();
        owned.extend_from_slice(&[0, 0]);
        &owned
    };
    let mut wide = vec![0u16; 32768];
    let ok = unsafe { SHGetPathFromIDListEx(bytes.as_ptr().cast(), &mut wide, GPFIDL_DEFAULT) };
    if !ok.as_bool() {
        return None;
    }
    let len = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    let path = String::from_utf16_lossy(&wide[..len]);
    (!path.is_empty()).then(|| PathBuf::from(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).chain(u32::MAX.to_le_bytes()).collect()
    }

    #[test]
    fn a_filter_spec_names_the_extension_native_uses() {
        assert_eq!(extension_for_filter("*.nb"), "nb");
        assert_eq!(extension_for_filter("*.TXT;*.md"), "txt");
        assert_eq!(extension_for_filter("*.*"), "*");
        assert_eq!(extension_for_filter("*"), "*");
        assert_eq!(extension_for_filter(""), "*");
        assert_eq!(extension_for_filter("*.tar.gz"), "gz");
        assert_eq!(extension_for_filter("no extension"), "*");
    }

    #[test]
    fn the_order_is_newest_first_and_ends_at_the_terminator() {
        assert_eq!(parse_order(&order(&[1, 0])), [1, 0]);
        assert_eq!(parse_order(&order(&[])), [] as [u32; 0]);
        // (a truncated tail is not an entry)
        assert_eq!(parse_order(&[1, 0, 0, 0, 2]), [1]);
        assert_eq!(parse_order(&[1, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0]), [1]);
    }

    #[test]
    fn entries_follow_the_order_and_skip_what_the_value_cannot_name() {
        let values = |index: u32| match index {
            0 => Some(b"old".to_vec()),
            1 => Some(b"new".to_vec()),
            2 => Some(b"gone".to_vec()),
            _ => None,
        };
        let decode = |bytes: &[u8]| {
            if bytes == b"gone" { None } else { Some(PathBuf::from(String::from_utf8_lossy(bytes).into_owned())) }
        };
        assert_eq!(entries_in_order(&order(&[1, 2, 0, 7]), values, decode), [PathBuf::from("new"), PathBuf::from("old")]);
    }

    /// The shell answers a PIDL's path in its long form (and without the trailing slash `temp_dir`
    /// may carry); a test's temp folder can arrive as its 8.3 name on CI. Compare the long form.
    fn long_path(p: &Path) -> PathBuf {
        let c = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let s = c.to_string_lossy();
        PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s))
    }

    #[test]
    fn a_pidl_round_trips_through_the_shell() {
        let dir = long_path(&std::env::temp_dir());
        let bytes = path_pidl(&dir).expect("a PIDL for the temp folder");
        assert_eq!(pidl_path(&bytes), Some(dir.clone()));
        // (a Save answer that does not exist yet still gets the item id Windows stores)
        let missing = dir.join(format!("rustyfiles-mru-missing-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&missing);
        let bytes = path_pidl(&missing).expect("a PIDL for a name that does not exist yet");
        assert_eq!(pidl_path(&bytes), Some(missing));
    }

    fn test_root(name: &str) -> String {
        format!(
            r"Software\rustyfiles-tests\{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        )
    }

    #[test]
    fn remember_writes_the_native_key_and_moves_the_newest_to_the_front() {
        let dir = std::env::temp_dir().join(format!("rustyfiles-mru-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = long_path(&dir);
        let one = dir.join("one.nb.txt");
        let two = dir.join("two.nb.txt");
        std::fs::write(&one, b"").unwrap();
        std::fs::write(&two, b"").unwrap();
        let key = test_root("ext");
        remember_one_in(&format!(r"{key}\txt"), &one);
        remember_one_in(&format!(r"{key}\txt"), &two);
        assert_eq!(recent_paths_from_key(&format!(r"{key}\txt")), vec![two.clone(), one.clone()], "newest first");
        // the same file again moves to the front without adding a value
        remember_one_in(&format!(r"{key}\txt"), &one);
        assert_eq!(recent_paths_from_key(&format!(r"{key}\txt")), vec![one, two]);
        let _ = windows_registry::CURRENT_USER.remove_tree(&key);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_answer_is_offered_to_both_the_type_and_all_files_lists() {
        let dir = std::env::temp_dir().join(format!("rustyfiles-mru-both-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = long_path(&dir);
        let one = dir.join("one.nb");
        let two = dir.join("two.nb");
        std::fs::write(&one, b"").unwrap();
        std::fs::write(&two, b"").unwrap();
        let key = test_root("both");
        remember_in(&key, &one);
        remember_in(&key, &two);
        assert_eq!(recent_paths_from_key(&format!(r"{key}\*")), vec![two.clone(), one.clone()], "all files, newest first");
        assert_eq!(recent_paths_from_key(&format!(r"{key}\nb")), vec![two.clone(), one.clone()], "the extension's list, newest first");
        // A Save name that does not exist yet is still a name the dialog offers.
        let missing = dir.join("not-created.nb");
        remember_in(&key, &missing);
        assert_eq!(recent_paths_from_key(&format!(r"{key}\*"))[0], missing.clone());
        assert_eq!(recent_paths_from_key(&format!(r"{key}\nb"))[0], missing);
        let _ = windows_registry::CURRENT_USER.remove_tree(&key);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_list_keeps_the_native_twenty_names() {
        let dir = std::env::temp_dir().join(format!("rustyfiles-mru-cap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = long_path(&dir);
        let key = test_root("cap");
        let mut paths = Vec::new();
        for i in 0..22 {
            let path = dir.join(format!("{i}.cap"));
            std::fs::write(&path, b"").unwrap();
            remember_one_in(&format!(r"{key}\cap"), &path);
            paths.push(path);
        }
        let kept = recent_paths_from_key(&format!(r"{key}\cap"));
        assert_eq!(kept.len(), 20);
        assert_eq!(kept[0], paths[21], "the newest is first");
        assert!(!kept.contains(&paths[0]), "the two oldest left the list");
        let _ = windows_registry::CURRENT_USER.remove_tree(&key);
        std::fs::remove_dir_all(&dir).ok();
    }
}
