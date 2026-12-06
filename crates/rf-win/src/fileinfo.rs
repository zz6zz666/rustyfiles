//! Facts for the Properties window: times, attributes, size on disk, default app. Blocking
//! (disk / registry): call off the UI thread.

use std::ffi::c_void;
use std::os::windows::fs::MetadataExt;
use std::path::Path;

use windows::Win32::Foundation::{ERROR_MORE_DATA, NO_ERROR};
use windows::Win32::NetworkManagement::WNet::{
    UNIVERSAL_NAME_INFO_LEVEL, UNIVERSAL_NAME_INFOW, WNetGetUniversalNameW,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, DecryptFileW, EncryptFileW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetCompressedFileSizeW, GetDiskFreeSpaceW, GetVolumeInformationW, GetVolumePathNameW,
    INVALID_FILE_SIZE, OPEN_EXISTING, SetFileAttributesW,
};
use windows::Win32::UI::Shell::{ASSOCF_INIT_IGNOREUNKNOWN, ASSOCSTR_FRIENDLYAPPNAME, AssocQueryStringW};
use windows::core::{PCWSTR, PWSTR, w};

use crate::wide::{from_wide, wide};

#[derive(Debug, Clone, Default)]
pub struct Info {
    pub is_dir: bool,
    pub size: u64,
    /// Allocated size (compression / sparse / cluster rounding). Files only.
    pub size_on_disk: Option<u64>,
    pub created_ms: i64,
    pub modified_ms: i64,
    pub accessed_ms: i64,
    pub attrs: u32,
    /// Friendly name of the app that opens this type ("Fotoğraflar"). Files only.
    pub opens_with: Option<String>,
}

fn ms(t: std::io::Result<std::time::SystemTime>) -> i64 {
    t.ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn info(path: &Path) -> std::io::Result<Info> {
    let m = std::fs::metadata(path)?;
    let is_dir = m.is_dir();
    Ok(Info {
        is_dir,
        size: if is_dir { 0 } else { m.len() },
        size_on_disk: if is_dir { None } else { size_on_disk(path) },
        created_ms: ms(m.created()),
        modified_ms: ms(m.modified()),
        accessed_ms: ms(m.accessed()),
        attrs: m.file_attributes(),
        opens_with: if is_dir { None } else { opens_with(path) },
    })
}

/// Bytes the file occupies: compressed size rounded up to whole clusters.
pub fn size_on_disk(path: &Path) -> Option<u64> {
    let w = wide(path);
    let mut high = 0u32;
    let low = unsafe { GetCompressedFileSizeW(PCWSTR(w.as_ptr()), Some(&mut high)) };
    if low == INVALID_FILE_SIZE && unsafe { windows::Win32::Foundation::GetLastError() }.0 != 0 {
        return None;
    }
    let raw = ((high as u64) << 32) | low as u64;
    let cluster = cluster_size(path).unwrap_or(4096).max(1);
    Some(raw.div_ceil(cluster) * cluster)
}

fn cluster_size(path: &Path) -> Option<u64> {
    let root = path.ancestors().last()?.to_path_buf();
    let mut r = root.to_string_lossy().to_string();
    if !r.ends_with('\\') {
        r.push('\\');
    }
    let w = wide(r);
    let (mut spc, mut bps, mut free, mut total) = (0u32, 0u32, 0u32, 0u32);
    unsafe { GetDiskFreeSpaceW(PCWSTR(w.as_ptr()), Some(&mut spc), Some(&mut bps), Some(&mut free), Some(&mut total)) }.ok()?;
    Some(spc as u64 * bps as u64)
}

/// Friendly name of the default app for the file's type.
pub fn opens_with(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_string_lossy().to_string();
    let ext = wide(format!(".{ext}"));
    let mut buf = [0u16; 260];
    let mut len = buf.len() as u32;
    unsafe {
        AssocQueryStringW(ASSOCF_INIT_IGNOREUNKNOWN, ASSOCSTR_FRIENDLYAPPNAME, PCWSTR(ext.as_ptr()), w!("open"), Some(PWSTR(buf.as_mut_ptr())), &mut len)
            .ok()
            .ok()?;
    }
    Some(from_wide(&buf)).filter(|s| !s.is_empty())
}

fn zone_stream(path: &Path) -> std::ffi::OsString {
    let mut s = path.as_os_str().to_owned();
    s.push(":Zone.Identifier");
    s
}

/// Whether Windows treats the file as downloaded (its Zone.Identifier stream names the Internet
/// or Restricted zone): Explorer's "This file came from another computer… Unblock".
pub fn zone_blocked(path: &Path) -> bool {
    std::fs::read(zone_stream(path)).is_ok_and(|b| {
        // usually ANSI, sometimes UTF-16 (written by other tools)
        let text = if b.starts_with(&[0xff, 0xfe]) {
            String::from_utf16_lossy(&b[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>())
        } else {
            String::from_utf8_lossy(&b).into_owned()
        };
        text.lines().any(|l| l.trim().strip_prefix("ZoneId=").and_then(|v| v.trim().parse::<u32>().ok()).is_some_and(|z| z >= 3))
    })
}

/// The named data streams of a file or folder (NTFS alternate data streams): (name, bytes).
/// The unnamed stream, which is the file's own content, is left out. Empty on file systems
/// without streams and for items that can't be read.
pub fn streams(path: &Path) -> Vec<(String, u64)> {
    use windows::Win32::Storage::FileSystem::{FindClose, FindFirstStreamW, FindNextStreamW, FindStreamInfoStandard, WIN32_FIND_STREAM_DATA};
    let mut out = Vec::new();
    let w = wide(path);
    let mut data = WIN32_FIND_STREAM_DATA::default();
    unsafe {
        let Ok(h) = FindFirstStreamW(PCWSTR(w.as_ptr()), FindStreamInfoStandard, &mut data as *mut _ as *mut _, Some(0)) else { return out };
        loop {
            // ":name:$DATA" (the unnamed one is "::$DATA")
            let raw = from_wide(&data.cStreamName);
            if let Some(name) = stream_name(&raw) {
                out.push((name.to_string(), data.StreamSize.max(0) as u64));
            }
            if FindNextStreamW(h, &mut data as *mut _ as *mut _).is_err() {
                break;
            }
        }
        let _ = FindClose(h);
    }
    out
}

/// ":Zone.Identifier:$DATA" -> "Zone.Identifier"; None for the unnamed stream ("::$DATA").
fn stream_name(raw: &str) -> Option<&str> {
    let rest = raw.strip_prefix(':')?;
    let name = rest.split(':').next().unwrap_or(rest);
    (!name.is_empty()).then_some(name)
}

/// Marks a file as come from another computer (the Internet zone), as a browser marks a download: SmartScreen then asks before a
/// program in it runs and Office opens its documents in Protected View. Ferry marks what it receives. A file system without named
/// streams (FAT32, exFAT) cannot carry the mark: an error, which the caller may ignore.
pub fn mark_downloaded(path: &Path, from: &str) -> std::io::Result<()> {
    let from: String = from.chars().filter(|c| !c.is_control()).collect();
    std::fs::write(zone_stream(path), format!("[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl={from}\r\n"))
}

/// Removes the downloaded mark (the Zone.Identifier stream), as Explorer's "Unblock" does.
pub fn unblock(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(zone_stream(path)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

/// Sets / clears read-only and hidden, keeping the other attribute bits.
pub fn set_flags(path: &Path, readonly: Option<bool>, hidden: Option<bool>) -> std::io::Result<()> {
    let cur = std::fs::metadata(path)?.file_attributes();
    let mut a = cur;
    let mut put = |bit: u32, on: Option<bool>| match on {
        Some(true) => a |= bit,
        Some(false) => a &= !bit,
        None => {}
    };
    put(FILE_ATTRIBUTE_READONLY.0, readonly);
    put(FILE_ATTRIBUTE_HIDDEN.0, hidden);
    if a == cur {
        return Ok(());
    }
    let w = wide(path);
    unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(a)) }.map_err(|e| std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF))
}

pub const ARCHIVE: u32 = 0x20;
pub const NOT_INDEXED: u32 = 0x2000;
pub const COMPRESSED: u32 = 0x800;
pub const ENCRYPTED: u32 = 0x4000;
const READONLY: u32 = 0x1;
const HIDDEN: u32 = 0x2;
const REPARSE_POINT: u32 = 0x400;
/// The bits `set_attrs` is allowed to change.
const SETTABLE: u32 = READONLY | HIDDEN | ARCHIVE | NOT_INDEXED;

fn os_err(e: windows::core::Error) -> std::io::Error {
    std::io::Error::from_raw_os_error(e.code().0 & 0xFFFF)
}

/// Sets the bits in `set` and clears those in `clear` among READONLY/HIDDEN/ARCHIVE/NOT_CONTENT_INDEXED
/// (others ignored), keeping the rest. Acts on a link itself, not its target.
pub fn set_attrs(path: &Path, set: u32, clear: u32) -> std::io::Result<()> {
    set_attrs_changed(path, set, clear).map(|_| ())
}

/// Like `set_attrs`; true when the attributes actually changed.
fn set_attrs_changed(path: &Path, set: u32, clear: u32) -> std::io::Result<bool> {
    let cur = std::fs::symlink_metadata(path)?.file_attributes();
    let a = (cur & !(clear & SETTABLE)) | (set & SETTABLE);
    if a == cur {
        return Ok(false);
    }
    // SetFileAttributes refuses 0: "no attributes" is FILE_ATTRIBUTE_NORMAL
    let a = if a == 0 { 0x80 } else { a };
    let w = wide(path);
    unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(a)) }.map_err(os_err)?;
    Ok(true)
}

/// `set_attrs` on the folder and everything under it (reparse points / junctions are changed themselves but
/// not entered). Returns how many items changed; the first error stops. `cancel` is polled per item and ends
/// the walk early with what was done so far.
pub fn set_attrs_tree(dir: &Path, set: u32, clear: u32, cancel: &dyn Fn() -> bool) -> std::io::Result<usize> {
    let mut changed = 0usize;
    if cancel() {
        return Ok(0);
    }
    if set_attrs_changed(dir, set, clear)? {
        changed += 1;
    }
    if std::fs::symlink_metadata(dir)?.file_attributes() & REPARSE_POINT != 0 {
        return Ok(changed);
    }
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d)? {
            if cancel() {
                return Ok(changed);
            }
            let p = e?.path();
            if set_attrs_changed(&p, set, clear)? {
                changed += 1;
            }
            let m = std::fs::symlink_metadata(&p)?;
            if m.is_dir() && m.file_attributes() & REPARSE_POINT == 0 {
                stack.push(p);
            }
        }
    }
    Ok(changed)
}

/// NTFS compression on or off for a file or folder (FSCTL_SET_COMPRESSION, COMPRESSION_FORMAT_DEFAULT / NONE;
/// a folder only changes what new files get).
pub fn set_compressed(path: &Path, on: bool) -> std::io::Result<()> {
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Ioctl::FSCTL_SET_COMPRESSION;
    let w = wide(path);
    let h = unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            0xC000_0000, // GENERIC_READ | GENERIC_WRITE
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS, // lets a folder be opened
            None,
        )
    }
    .map_err(os_err)?;
    let fmt: u16 = if on { 1 } else { 0 }; // COMPRESSION_FORMAT_DEFAULT / COMPRESSION_FORMAT_NONE
    let mut ret = 0u32;
    let r = unsafe { DeviceIoControl(h, FSCTL_SET_COMPRESSION, Some(&fmt as *const u16 as *const _), 2, None, 0, Some(&mut ret), None) };
    let _ = unsafe { windows::Win32::Foundation::CloseHandle(h) };
    r.map_err(os_err)
}

/// EFS encryption on or off (EncryptFileW / DecryptFileW).
pub fn set_encrypted(path: &Path, on: bool) -> std::io::Result<()> {
    let w = wide(path);
    if on {
        unsafe { EncryptFileW(PCWSTR(w.as_ptr())) }.map_err(os_err)
    } else {
        unsafe { DecryptFileW(PCWSTR(w.as_ptr()), None) }.map_err(os_err)
    }
}

/// The file-system name of the volume holding `path` ("NTFS", "exFAT", …). Blocking on a
/// network path.
pub fn volume_filesystem(path: &Path) -> Option<String> {
    let w = wide(path);
    let mut root = [0u16; 261];
    if unsafe { GetVolumePathNameW(PCWSTR(w.as_ptr()), &mut root) }.is_err() {
        return None;
    }
    let mut fs = [0u16; 261];
    if unsafe {
        GetVolumeInformationW(PCWSTR(root.as_ptr()), None, None, None, None, Some(&mut fs))
    }
    .is_err()
    {
        return None;
    }
    Some(from_wide(&fs))
}

/// Whether Windows' file dialog offers "Show previous versions" for `path`: its volume is
/// NTFS and the item is a normal local file-system item. Cloud placeholders (offline /
/// recall-on-open / recall-on-data-access, such as an online-only WPS cloud file) do not get
/// the command; a plain reparse point (a junction, or a cloud file Windows keeps on this
/// device and still tags as a reparse point) does. Measured with `--native`: a local NTFS
/// file and a junction have it, while an online-only WPS cloud file on the same C: volume and
/// files on FAT/exFAT do not. A shell item without a path never reaches here.
pub fn supports_previous_versions(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !previous_versions_attributes_allow(meta.file_attributes()) {
        return false;
    }
    volume_filesystem(path).is_some_and(|fs| fs.eq_ignore_ascii_case("NTFS"))
}

/// FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.
/// A cloud placeholder carries these; Windows' dialog leaves its previous-versions command out
/// even when the volume is NTFS. FILE_ATTRIBUTE_REPARSE_POINT alone is not a reason to leave it
/// out: a junction, and a WPS cloud file Windows keeps on this device, both keep that bit and
/// both get the command (measured with `--native`).
fn previous_versions_attributes_allow(attrs: u32) -> bool {
    attrs & (0x1000 | 0x4_0000 | 0x40_0000) == 0
}

/// The shell folder Windows' dialog navigates to for "Show previous versions".
pub const PREVIOUS_VERSIONS_RESULTS: &str = "::{A3C3D402-E56C-4033-95F7-4885E80B0111}";

/// Whether `parsing` is a previous-versions results location. Windows lets its own system
/// command reach this folder even when `SetNavigationRoot` limits the app's navigation; the
/// picker's root check must not refuse it.
pub fn is_previous_versions_parsing(parsing: &str) -> bool {
    parsing
        .get(..PREVIOUS_VERSIONS_RESULTS.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(PREVIOUS_VERSIONS_RESULTS))
}

/// The shell location Windows' dialog navigates to when its "Show previous versions" item is
/// chosen: the Previous Versions Results folder's query for `path`. Native builds
/// `::{A3C3D402-E56C-4033-95F7-4885E80B0111},Attributes:0013=<attrs>&UNC=<path>&IsLocal:000b=-1&Name=<name>&`
/// (measured with `--probe-folder`); the local drive is addressed through its administrative
/// share, `\\localhost\C$\...`. Value escaping is not a URL: spaces, Chinese, `#`, `$`, `+` and
/// `,` stay literal, while `%`, `&`, `=`, `;` and `\` become `%XX` (measured with names that
/// contain each).
pub fn previous_versions_parsing_name(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    let attrs = meta.file_attributes();
    previous_versions_attributes_allow(attrs).then_some(())?;
    let name = path.file_name()?.to_string_lossy();
    let unc = previous_versions_unc(path)?;
    let is_local = previous_versions_is_local(path);
    Some(format!(
        "{PREVIOUS_VERSIONS_RESULTS},Attributes:0013={attrs}&UNC={}&IsLocal:000b={is_local}&Name={}&",
        previous_versions_escape(&unc),
        previous_versions_escape(&name)
    ))
}

/// Native sets `IsLocal:000b=-1` for a local drive path and `0` for a UNC path (measured with
/// `--probe-folder` over `\\localhost\C$`). A drive letter that is a mapped network drive is a
/// network path too.
fn previous_versions_is_local(path: &Path) -> &'static str {
    if path.to_string_lossy().starts_with(r"\\") || mapped_drive_unc(path).is_some() {
        "0"
    } else {
        "-1"
    }
}

/// A local drive path as the administrative share native uses in the previous-versions query;
/// an existing UNC path stays as it is, and a mapped drive is resolved to the share it names.
fn previous_versions_unc(path: &Path) -> Option<String> {
    let s = path.to_string_lossy();
    if s.starts_with(r"\\") {
        return Some(s.into_owned());
    }
    if let Some(unc) = mapped_drive_unc(path) {
        return Some(unc);
    }
    let bytes = s.as_bytes();
    if bytes.len() >= 3 && bytes[1] == b':' && matches!(bytes[2], b'\\' | b'/') {
        let drive = s[..1].to_ascii_uppercase();
        return Some(format!("\\\\localhost\\{drive}${}", &s[2..]));
    }
    None
}

/// The UNC path of a path on a mapped network drive (`Z:\x` → `\\server\share\x`). A local
/// drive or a path that is not connected answers `None`.
fn mapped_drive_unc(path: &Path) -> Option<String> {
    let w = wide(path);
    // (Windows 11 answers ERROR_INVALID_PARAMETER for a null buffer, though the documentation
    // says that form asks for the size; start with a real buffer and grow it on ERROR_MORE_DATA)
    let mut size = 1024u32;
    let mut buf = vec![0u8; size as usize];
    let mut rc = unsafe {
        WNetGetUniversalNameW(
            PCWSTR(w.as_ptr()),
            UNIVERSAL_NAME_INFO_LEVEL,
            buf.as_mut_ptr() as *mut c_void,
            &mut size,
        )
    };
    if rc == ERROR_MORE_DATA && size as usize > buf.len() {
        buf.resize(size as usize, 0);
        rc = unsafe {
            WNetGetUniversalNameW(
                PCWSTR(w.as_ptr()),
                UNIVERSAL_NAME_INFO_LEVEL,
                buf.as_mut_ptr() as *mut c_void,
                &mut size,
            )
        };
    }
    if rc != NO_ERROR {
        return None;
    }
    let info = unsafe { &*(buf.as_ptr() as *const UNIVERSAL_NAME_INFOW) };
    if info.lpUniversalName.is_null() {
        return None;
    }
    let mut len = 0usize;
    unsafe {
        while *info.lpUniversalName.0.add(len) != 0 {
            len += 1;
        }
        Some(from_wide(std::slice::from_raw_parts(
            info.lpUniversalName.0,
            len,
        )))
    }
}

fn previous_versions_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '%' => out.push_str("%25"),
            '&' => out.push_str("%26"),
            '=' => out.push_str("%3D"),
            ';' => out.push_str("%3B"),
            '\\' => out.push_str("%5C"),
            _ => out.push(c),
        }
    }
    out
}

/// What the volume holding `path` supports: (compression, encryption), from the FILE_FILE_COMPRESSION /
/// FILE_SUPPORTS_ENCRYPTION flags of GetVolumeInformationW.
pub fn volume_caps(path: &Path) -> (bool, bool) {
    let w = wide(path);
    let mut root = [0u16; 261];
    if unsafe { GetVolumePathNameW(PCWSTR(w.as_ptr()), &mut root) }.is_err() {
        return (false, false);
    }
    let mut flags = 0u32;
    if unsafe { GetVolumeInformationW(PCWSTR(root.as_ptr()), None, None, None, Some(&mut flags), None) }.is_err() {
        return (false, false);
    }
    (flags & 0x10 != 0, flags & 0x2_0000 != 0)
}

/// The path a folder is shared as on the network (`\\PC\Paylaşım`), from the LanmanServer share list
/// (REG_MULTI_SZ values holding `Path=...`). Case-insensitive; admin shares (ending in `$`) are ignored.
/// None when not shared or the list is not readable.
pub fn share_of(dir: &Path) -> Option<String> {
    let key = windows_registry::LOCAL_MACHINE.open(r"SYSTEM\CurrentControlSet\Services\LanmanServer\Shares").ok()?;
    let want = dir.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
    for (name, _) in key.values().ok()? {
        if name.ends_with('$') {
            continue;
        }
        let Ok(lines) = key.get_multi_string(&name) else { continue };
        let path = lines.iter().find_map(|l| l.strip_prefix("Path=")).map(|p| p.trim_end_matches(['\\', '/']).to_lowercase());
        if path.as_deref() == Some(want.as_str()) {
            let pc = std::env::var("COMPUTERNAME").unwrap_or_default();
            return Some(format!(r"\\{pc}\{name}"));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    /// A stream written to a file is listed with its size; the file's own content is not.
    #[test]
    fn named_streams_are_listed() {
        assert_eq!(super::stream_name(":Zone.Identifier:$DATA"), Some("Zone.Identifier"));
    }

    #[test]
    fn a_marked_file_is_blocked_until_unblocked() {
        let dir = std::env::temp_dir().join(format!("rf-motw-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("got.exe");
        std::fs::write(&f, b"MZ").unwrap();
        assert!(!super::zone_blocked(&f));
        super::mark_downloaded(&f, "ferry://Mac\u{0}").unwrap();
        assert!(super::zone_blocked(&f));
        super::unblock(&f).unwrap();
        assert!(!super::zone_blocked(&f));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(super::stream_name("::$DATA"), None);
        let f = std::env::temp_dir().join(format!("rf-streams-{}.txt", std::process::id()));
        std::fs::write(&f, b"content").unwrap();
        assert!(super::streams(&f).is_empty());
        let mut named = f.as_os_str().to_owned();
        named.push(":not");
        // (a volume without streams, FAT or a RAM disk: nothing to check)
        if std::fs::write(&named, b"12345").is_ok() {
            assert_eq!(super::streams(&f), vec![("not".to_string(), 5)]);
        }
        let _ = std::fs::remove_file(&f);
    }

    #[test]
    fn archive_and_not_indexed_toggle() {
        let dir = std::env::temp_dir().join(format!("rf-attrs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.txt");
        std::fs::write(&f, b"x").unwrap();
        super::set_attrs(&f, super::NOT_INDEXED, super::ARCHIVE).unwrap();
        let a = super::info(&f).unwrap().attrs;
        assert!(a & super::NOT_INDEXED != 0 && a & super::ARCHIVE == 0);
        super::set_attrs(&f, super::ARCHIVE, super::NOT_INDEXED).unwrap();
        let a = super::info(&f).unwrap().attrs;
        assert!(a & super::NOT_INDEXED == 0 && a & super::ARCHIVE != 0);
        // bits outside the four are ignored
        super::set_attrs(&f, super::COMPRESSED | super::ENCRYPTED, 0).unwrap();
        assert!(super::info(&f).unwrap().attrs & (super::COMPRESSED | super::ENCRYPTED) == 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn compression_toggles_on_ntfs() {
        let dir = std::env::temp_dir().join(format!("rf-compress-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.txt");
        std::fs::write(&f, vec![b'a'; 100_000]).unwrap();
        if super::volume_caps(&f).0 {
            super::set_compressed(&f, true).unwrap();
            assert!(super::info(&f).unwrap().attrs & super::COMPRESSED != 0);
            super::set_compressed(&f, false).unwrap();
            assert!(super::info(&f).unwrap().attrs & super::COMPRESSED == 0);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn attrs_tree_and_share_lookup() {
        use super::{NOT_INDEXED, info, set_attrs_tree};
        let dir = std::env::temp_dir().join(format!("rf-attrs-tree-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("alt/derin")).unwrap();
        std::fs::write(dir.join("a.txt"), b"x").unwrap();
        std::fs::write(dir.join("alt/b.txt"), b"x").unwrap();
        std::fs::write(dir.join("alt/derin/c.txt"), b"x").unwrap();
        // 3 folders (the root, alt, derin) + 3 files
        assert_eq!(set_attrs_tree(&dir, NOT_INDEXED, 0, &|| false).unwrap(), 6);
        assert!(info(&dir.join("alt/derin/c.txt")).unwrap().attrs & NOT_INDEXED != 0);
        assert!(info(&dir).unwrap().attrs & NOT_INDEXED != 0);
        assert_eq!(set_attrs_tree(&dir, NOT_INDEXED, 0, &|| false).unwrap(), 0);
        assert_eq!(set_attrs_tree(&dir, 0, NOT_INDEXED, &|| true).unwrap(), 0); // cancelled at once
        assert_eq!(set_attrs_tree(&dir, 0, NOT_INDEXED, &|| false).unwrap(), 6);
        assert_eq!(super::share_of(&dir), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn downloaded_mark_is_read_and_removed() {
        let p = std::env::temp_dir().join(format!("rf-zone-{}.exe", std::process::id()));
        std::fs::write(&p, b"MZ").unwrap();
        assert!(!super::zone_blocked(&p));
        std::fs::write(super::zone_stream(&p), "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://example.com/\r\n").unwrap();
        assert!(super::zone_blocked(&p));
        super::unblock(&p).unwrap();
        assert!(!super::zone_blocked(&p));
        assert_eq!(std::fs::read(&p).unwrap(), b"MZ"); // the file itself untouched
        super::unblock(&p).unwrap(); // nothing to remove: fine
        // a local-intranet mark is not a block
        std::fs::write(super::zone_stream(&p), "[ZoneTransfer]\r\nZoneId=1\r\n").unwrap();
        assert!(!super::zone_blocked(&p));
        std::fs::remove_file(&p).unwrap();
    }

    use super::*;

    #[test]
    fn info_and_flags_roundtrip() {
        let dir = std::env::temp_dir().join(format!("rf-fileinfo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.txt");
        std::fs::write(&f, vec![b'x'; 10]).unwrap();
        let i = info(&f).unwrap();
        assert_eq!(i.size, 10);
        assert!(i.size_on_disk.unwrap() >= 10 || i.size_on_disk == Some(0));
        set_flags(&f, Some(true), Some(true)).unwrap();
        let a = info(&f).unwrap().attrs;
        assert!(a & FILE_ATTRIBUTE_READONLY.0 != 0 && a & FILE_ATTRIBUTE_HIDDEN.0 != 0);
        set_flags(&f, Some(false), Some(false)).unwrap();
        let a = info(&f).unwrap().attrs;
        assert!(a & FILE_ATTRIBUTE_READONLY.0 == 0 && a & FILE_ATTRIBUTE_HIDDEN.0 == 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn previous_versions_skip_cloud_placeholders_but_not_plain_reparse_points() {
        assert!(previous_versions_attributes_allow(0));
        assert!(
            previous_versions_attributes_allow(0x20),
            "Archive alone is a normal file"
        );
        assert!(
            previous_versions_attributes_allow(0x400),
            "a junction is a reparse point and Windows shows the command (measured)"
        );
        assert!(
            previous_versions_attributes_allow(0x410),
            "a directory junction"
        );
        assert!(
            previous_versions_attributes_allow(0x80420),
            "a WPS cloud file kept on this device keeps its reparse tag"
        );
        assert!(!previous_versions_attributes_allow(0x1000), "offline");
        assert!(
            !previous_versions_attributes_allow(0x4_0000),
            "recall on open"
        );
        assert!(
            !previous_versions_attributes_allow(0x40_0000),
            "recall on data access"
        );
        assert!(
            !previous_versions_attributes_allow(0x401620),
            "an online-only WPS cloud file"
        );
    }

    #[test]
    fn previous_versions_query_escapes_like_windows() {
        // measured from Windows' own dialog with a selected file whose name had every case
        assert_eq!(
            previous_versions_escape("中文 文件 #%&=.txt"),
            "中文 文件 #%25%26%3D.txt"
        );
        assert_eq!(previous_versions_escape(r"C:\a\b"), "C:%5Ca%5Cb");
        assert_eq!(previous_versions_escape("a=b + c,d;e"), "a%3Db + c,d%3Be");
    }

    #[test]
    fn previous_versions_locations_are_recognized_under_a_navigation_root() {
        assert!(is_previous_versions_parsing(
            "::{A3C3D402-E56C-4033-95F7-4885E80B0111},Attributes:0013=32&UNC=x&Name=y&"
        ));
        assert!(is_previous_versions_parsing(
            &PREVIOUS_VERSIONS_RESULTS.to_ascii_lowercase()
        ));
        assert!(!is_previous_versions_parsing("C:\\Users\\a.txt"));
        assert!(!is_previous_versions_parsing(
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"
        ));
    }

    #[test]
    fn previous_versions_uses_the_local_administrative_share() {
        assert_eq!(
            previous_versions_unc(Path::new(r"C:\Users\a.txt")).as_deref(),
            Some(r"\\localhost\C$\Users\a.txt")
        );
        assert_eq!(
            previous_versions_unc(Path::new(r"d:\x\y")).as_deref(),
            Some(r"\\localhost\D$\x\y")
        );
        assert_eq!(
            previous_versions_unc(Path::new(r"\\server\share\a.txt")).as_deref(),
            Some(r"\\server\share\a.txt")
        );
        assert_eq!(previous_versions_unc(Path::new(r"relative\a.txt")), None);
        assert_eq!(
            previous_versions_is_local(Path::new(r"C:\Users\a.txt")),
            "-1"
        );
        assert_eq!(
            previous_versions_is_local(Path::new(r"\\server\share\a.txt")),
            "0"
        );
        assert_eq!(
            mapped_drive_unc(Path::new(r"C:\Users\a.txt")),
            None,
            "a local drive is not a mapping"
        );
    }

    /// Manual: `RF_VERB_FILE=<path> cargo test -p rf-win previous_versions_volume_probe -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn previous_versions_volume_probe() {
        let p = std::path::PathBuf::from(
            std::env::var("RF_VERB_FILE").unwrap_or_else(|_| std::env::var("USERPROFILE").unwrap()),
        );
        println!(
            "previous versions on {p:?}: fs={:?} supported={}",
            volume_filesystem(&p),
            supports_previous_versions(&p)
        );
    }
}
