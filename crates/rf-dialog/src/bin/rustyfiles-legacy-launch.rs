//! Starts the old-API dialog hooks after sign-in without a scripting host: reads the per-user
//! dialog registration, waits until the app has written it (the app copies the DLLs and registers
//! them while it starts), and starts the injector of each bitness.
//!
//! Usage: `rustyfiles-legacy-launch.exe [--dry-run]`
//!
//! The "rustyfiles legacy dialogs" scheduled task runs this file from
//! `%ProgramData%\rustyfiles\legacy` with the user's highest token, so the injectors it starts
//! inherit that token and can hook elevated programs too. Running it by hand works as well; a
//! second injector of the same bitness exits at once (see `rustyfiles-dialog-hook`), so the task
//! firing twice does not install two hooks.

// (the test harness needs a console to report failures)
#![cfg_attr(not(test), windows_subsystem = "windows")]

use std::io::Write as _;
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, RegCloseKey, RegOpenKeyExW, RegQueryValueExW};
use windows::Win32::System::SystemInformation::GetLocalTime;

/// The dialog classes' per-user registration. 32-bit apps read the explicit WOW6432Node view
/// (`rf_win::dialog_reg::CLASSES_X86`), not a WOW64-redirected `Classes` key: this key is shared
/// between the two bitnesses, so the view flag would still read the 64-bit one.
const KEY_X64: &str = r"Software\Classes\CLSID\{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}\InprocServer32";
const KEY_X86: &str = r"Software\Classes\WOW6432Node\CLSID\{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}\InprocServer32";

/// The app writes the registration after it starts; at sign-in this task can win that race.
const WAIT_FOR_REGISTRATION: Duration = Duration::from_secs(60);
const POLL_EVERY: Duration = Duration::from_millis(500);
const LOG_LIMIT: u64 = 64 << 10;
/// The injectors are console programs, but no console may appear at sign-in.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A string value's bytes as text, without the terminator. `bytes` is what `RegQueryValueExW`
/// reports; an odd or empty size is not a string.
fn text_from_wide_buffer(buffer: &[u16], bytes: u32) -> Option<String> {
    if bytes < 2 {
        return None;
    }
    let chars = (bytes as usize / 2).min(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..chars]);
    let text = text.trim_end_matches('\0');
    (!text.is_empty()).then(|| text.to_string())
}

/// The DLL registered under `subkey`, if any. The caller checks that the file still exists.
fn registered_dll(subkey: &str) -> Option<PathBuf> {
    let subkey = wide(subkey);
    let mut key = HKEY::default();
    // SAFETY: the subkey is NUL-terminated and outlives the calls; `key` is a valid out-pointer.
    let opened = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(subkey.as_ptr()), None, KEY_QUERY_VALUE, &mut key) };
    if opened != ERROR_SUCCESS {
        return None;
    }
    // (a dialog DLL's path is far below 32 Ki characters)
    let mut buffer = vec![0u16; 32 << 10];
    let mut bytes = (buffer.len() * std::mem::size_of::<u16>()) as u32;
    // SAFETY: the buffer holds `bytes` writable bytes and the default value is called by name NULL.
    let read = unsafe { RegQueryValueExW(key, PCWSTR::null(), None, None, Some(buffer.as_mut_ptr().cast()), Some(&mut bytes)) };
    // SAFETY: `key` was opened above.
    unsafe {
        let _ = RegCloseKey(key);
    }
    if read != ERROR_SUCCESS {
        return None;
    }
    text_from_wide_buffer(&buffer, bytes).map(PathBuf::from)
}

/// One line to `%LOCALAPPDATA%\rustyfiles\legacy-hook.log`, the file the installer and support
/// instructions point at. Kept under 64 KB, like the script this replaces.
struct Log {
    file: Option<std::fs::File>,
}

impl Log {
    /// Past this size the log starts over rather than growing without bound.
    fn rotates(len: u64) -> bool {
        len > LOG_LIMIT
    }

    fn open() -> Self {
        let Some(base) = std::env::var_os("LOCALAPPDATA") else {
            return Self { file: None };
        };
        let dir = PathBuf::from(base).join("rustyfiles");
        let path = dir.join("legacy-hook.log");
        if std::fs::metadata(&path).is_ok_and(|m| Self::rotates(m.len())) {
            let _ = std::fs::remove_file(&path);
        }
        let _ = std::fs::create_dir_all(&dir);
        let file = std::fs::OpenOptions::new().create(true).append(true).open(&path).ok();
        Self { file }
    }

    fn line(&mut self, text: &str) {
        let Some(file) = self.file.as_mut() else {
            return;
        };
        // local time, as the previous script wrote it: this log is read by a person
        let now = unsafe { GetLocalTime() };
        let _ = writeln!(
            file,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {text}",
            now.wYear, now.wMonth, now.wDay, now.wHour, now.wMinute, now.wSecond
        );
    }
}

fn start_hook(dir: &Path, injector: &str, bitness: &str, dll: &Path, dry_run: bool, log: &mut Log) {
    let injector = dir.join(injector);
    if !injector.is_file() {
        log.line(&format!("{bitness} injector not found: {}", injector.display()));
        return;
    }
    if dry_run {
        log.line(&format!("{bitness} hook (dry run): {}", dll.display()));
        return;
    }
    let mut command = Command::new(&injector);
    command
        .arg(dll)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    match command.spawn() {
        Ok(child) => log.line(&format!("{bitness} hook: {} (pid {})", dll.display(), child.id())),
        Err(error) => log.line(&format!("{bitness} injector {} did not start: {error}", injector.display())),
    }
}

fn main() {
    let dry_run = std::env::args().any(|argument| argument == "--dry-run");
    let mut log = Log::open();
    log.line(&format!("launcher {}-{}", env!("CARGO_PKG_VERSION"), env!("RUSTYFILES_COMMIT")));
    let Some(dir) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf)) else {
        log.line("can't find my own folder");
        return;
    };

    let deadline = Instant::now() + WAIT_FOR_REGISTRATION;
    let (mut dll64, mut dll86);
    loop {
        dll64 = registered_dll(KEY_X64).filter(|dll| dll.is_file());
        dll86 = registered_dll(KEY_X86).filter(|dll| dll.is_file());
        if (dll64.is_some() && dll86.is_some()) || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(POLL_EVERY);
    }

    match &dll64 {
        Some(dll) => start_hook(&dir, "rustyfiles-dialog-hook.exe", "x64", dll, dry_run, &mut log),
        None => log.line("x64 dialog registration not found"),
    }
    match &dll86 {
        Some(dll) => start_hook(&dir, "rustyfiles-dialog-hook-x86.exe", "x86", dll, dry_run, &mut log),
        None => log.line("x86 dialog registration not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_registry_string_loses_its_terminator() {
        let buffer: Vec<u16> = "C:\\Users\\x\\dialog.dll\0".encode_utf16().collect();
        let bytes = (buffer.len() * 2) as u32;
        assert_eq!(text_from_wide_buffer(&buffer, bytes).as_deref(), Some(r"C:\Users\x\dialog.dll"));
    }

    #[test]
    fn an_empty_or_odd_registry_value_is_not_a_path() {
        assert_eq!(text_from_wide_buffer(&[0], 0), None);
        assert_eq!(text_from_wide_buffer(&[0], 1), None);
        assert_eq!(text_from_wide_buffer(&[0], 2), None, "a lone terminator is an empty value");
    }

    #[test]
    fn the_log_only_rotates_past_its_limit() {
        assert!(!Log::rotates(LOG_LIMIT));
        assert!(Log::rotates(LOG_LIMIT + 1));
    }
}
